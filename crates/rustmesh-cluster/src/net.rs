//! Calls between servers over QUIC. Each call is its own stream, so a slow one does not hold
//! the others back.
use crate::identity::{Fingerprint, Identity};
use quinn::{
    Connection, Endpoint, RecvStream, SendStream, TransportConfig, VarInt,
    crypto::rustls::{QuicClientConfig, QuicServerConfig},
};
use rustls::{
    DigitallySignedStruct, DistinguishedName, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::CryptoProvider,
    pki_types::{CertificateDer, ServerName, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
};
use rustmesh_core::{Error, Result};
use serde::{Serialize, de::DeserializeOwned};
use std::{future::Future, net::SocketAddr, sync::Arc, time::Duration};
use tokio::time::timeout;

const PROTOCOL: &[u8] = b"rustmesh/1";
const MAX_HEADER: usize = 32 * 1024 * 1024;
/// A script plus some room.
const MAX_BODY: usize = 17 * 1024 * 1024;

/// Links stay between your own servers, both of them this program.
#[allow(deprecated, reason = "ring has no post-quantum exchange, and does not need a C toolchain")]
fn crypto() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Accepts one certificate, or any (`None`) and leaves the decision to the caller, who
/// always looks at [`Link::peer`]. Either way the other side proves it holds the key.
#[derive(Debug)]
struct Pinned {
    expected: Option<Fingerprint>,
    crypto: Arc<CryptoProvider>,
}

impl Pinned {
    fn check(&self, cert: &CertificateDer<'_>) -> Result<(), rustls::Error> {
        match self.expected {
            Some(f) if f != Fingerprint::of(cert) => {
                Err(rustls::Error::General("another server answered".into()))
            }
            _ => Ok(()),
        }
    }

    fn proof(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.crypto.signature_verification_algorithms;
        rustls::crypto::verify_tls13_signature(message, cert, dss, algorithms)
    }
}

const ONLY_13: &str = "QUIC always uses TLS 1.3";

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.check(cert).map(|()| ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General(ONLY_13.into()))
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.proof(message, cert, dss)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.crypto.signature_verification_algorithms.supported_schemes()
    }
}

impl ClientCertVerifier for Pinned {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        self.check(cert).map(|()| ClientCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General(ONLY_13.into()))
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.proof(message, cert, dss)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.crypto.signature_verification_algorithms.supported_schemes()
    }
}

fn transport() -> Arc<TransportConfig> {
    let mut t = TransportConfig::default();
    t.keep_alive_interval(Some(Duration::from_secs(2)));
    t.max_idle_timeout(Some(VarInt::from_u32(8_000).into()));
    t.max_concurrent_bidi_streams(VarInt::from_u32(4096));
    Arc::new(t)
}

fn unreachable(e: impl std::fmt::Display) -> Error {
    Error::Unavailable(format!("cannot reach the other server: {e}"))
}

/// This server's end of every link.
#[derive(Clone)]
pub struct Net {
    endpoint: Endpoint,
    identity: Arc<Identity>,
}

/// An open connection to another server.
#[derive(Clone)]
pub struct Link {
    connection: Connection,
    pub peer: Fingerprint,
}

/// A call from another server: answer it with [`Incoming::reply`] or take its streams.
pub struct Incoming {
    pub header: Vec<u8>,
    pub send: SendStream,
    pub receive: RecvStream,
}

async fn write(send: &mut SendStream, header: &[u8], body: &[u8]) -> Result<()> {
    let length = u32::try_from(header.len()).map_err(Error::internal)?;
    send.write_all(&length.to_be_bytes()).await.map_err(unreachable)?;
    send.write_all(header).await.map_err(unreachable)?;
    send.write_all(body).await.map_err(unreachable)
}

async fn read_header(receive: &mut RecvStream) -> Result<Vec<u8>> {
    let mut length = [0; 4];
    receive.read_exact(&mut length).await.map_err(unreachable)?;
    let length = u32::from_be_bytes(length) as usize;
    if length > MAX_HEADER {
        return Err(unreachable("the message is too large"));
    }
    let mut header = vec![0; length];
    receive.read_exact(&mut header).await.map_err(unreachable)?;
    Ok(header)
}

impl Net {
    pub fn bind(address: SocketAddr, identity: Identity) -> Result<Self> {
        let crypto = crypto();
        let anyone = Arc::new(Pinned { expected: None, crypto: crypto.clone() });
        let mut tls = rustls::ServerConfig::builder_with_provider(crypto)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(Error::internal)?
            .with_client_cert_verifier(anyone)
            .with_single_cert(vec![identity.cert.clone()], identity.key())
            .map_err(Error::internal)?;
        tls.alpn_protocols = vec![PROTOCOL.to_vec()];
        let tls = QuicServerConfig::try_from(tls).map_err(Error::internal)?;
        let mut config = quinn::ServerConfig::with_crypto(Arc::new(tls));
        config.transport_config(transport());
        let endpoint = Endpoint::server(config, address)
            .map_err(|e| Error::Internal(format!("cluster port {address}/udp: {e}")))?;
        Ok(Self { endpoint, identity: Arc::new(identity) })
    }

    pub fn fingerprint(&self) -> Fingerprint {
        self.identity.fingerprint
    }

    /// Connects to `address` (`host:port`) and fails unless `expected` answers there.
    pub async fn connect(&self, address: &str, expected: Fingerprint) -> Result<Link> {
        let crypto = crypto();
        let pinned = Arc::new(Pinned { expected: Some(expected), crypto: crypto.clone() });
        let mut tls = rustls::ClientConfig::builder_with_provider(crypto)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(Error::internal)?
            .dangerous()
            .with_custom_certificate_verifier(pinned)
            .with_client_auth_cert(vec![self.identity.cert.clone()], self.identity.key())
            .map_err(Error::internal)?;
        tls.alpn_protocols = vec![PROTOCOL.to_vec()];
        let tls = QuicClientConfig::try_from(tls).map_err(Error::internal)?;
        let mut config = quinn::ClientConfig::new(Arc::new(tls));
        config.transport_config(transport());
        // This end is IPv4 or IPv6, and can only reach its own kind.
        let v4 = self.endpoint.local_addr().map_err(Error::internal)?.is_ipv4();
        let target = tokio::net::lookup_host(address)
            .await
            .map_err(unreachable)?
            .find(|a| a.is_ipv4() == v4)
            .ok_or_else(|| unreachable(format!("{address} has no usable address")))?;
        let connecting =
            self.endpoint.connect_with(config, target, "rustmesh").map_err(unreachable)?;
        let connection = timeout(Duration::from_secs(5), connecting)
            .await
            .map_err(|_| unreachable("no answer. Is its cluster port open for UDP?"))?
            .map_err(unreachable)?;
        Ok(Link { connection, peer: expected })
    }

    /// Hands every incoming connection to `serve`, until [`Net::close`].
    pub async fn accept<F: Future<Output = ()> + Send + 'static>(&self, serve: impl Fn(Link) -> F) {
        while let Some(incoming) = self.endpoint.accept().await {
            // Handshakes in turn would let one stuck client delay everyone.
            let Ok(connecting) = incoming.accept() else { continue };
            if let Ok(Ok(connection)) = timeout(Duration::from_secs(5), connecting).await
                && let Some(peer) = peer_of(&connection)
            {
                tokio::spawn(serve(Link { connection, peer }));
            }
        }
    }

    pub async fn close(&self) {
        self.endpoint.close(VarInt::from_u32(0), b"closing");
        let _ = timeout(Duration::from_secs(2), self.endpoint.wait_idle()).await;
        // The socket lives until its last user is gone, and the next role needs the port now.
        if let Ok(other) = std::net::UdpSocket::bind("127.0.0.1:0") {
            let _ = self.endpoint.rebind(other);
        }
    }
}

fn peer_of(connection: &Connection) -> Option<Fingerprint> {
    let identity = connection.peer_identity()?;
    let chain = identity.downcast::<Vec<CertificateDer<'static>>>().ok()?;
    Some(Fingerprint::of(chain.first()?))
}

impl Link {
    pub fn is_open(&self) -> bool {
        self.connection.close_reason().is_none()
    }

    /// Resolves when the connection ends.
    pub async fn closed(&self) {
        self.connection.closed().await;
    }

    pub fn close(&self) {
        self.connection.close(VarInt::from_u32(0), b"done");
    }

    pub fn round_trip(&self) -> Duration {
        self.connection.rtt()
    }

    /// Asks for something and waits for the answer. Errors keep the meaning they had there.
    pub async fn call<R: DeserializeOwned>(
        &self,
        request: &impl Serialize,
        limit: Duration,
    ) -> Result<R> {
        Ok(self.call_with_body(request, limit).await?.0)
    }

    pub async fn call_with_body<R: DeserializeOwned>(
        &self,
        request: &impl Serialize,
        limit: Duration,
    ) -> Result<(R, Vec<u8>)> {
        let work = async {
            let (mut send, mut receive) = self.connection.open_bi().await.map_err(unreachable)?;
            let request = serde_json::to_vec(request).map_err(Error::internal)?;
            write(&mut send, &request, &[]).await?;
            send.finish().map_err(unreachable)?;
            let header = read_header(&mut receive).await?;
            let body = receive.read_to_end(MAX_BODY).await.map_err(unreachable)?;
            let reply: Result<R, Wire> = serde_json::from_slice(&header).map_err(unreachable)?;
            reply.map(|r| (r, body)).map_err(Error::from)
        };
        timeout(limit, work).await.map_err(|_| unreachable("it took too long"))?
    }

    /// Opens a stream for raw bytes in both directions, after a request.
    pub async fn tunnel(&self, request: &impl Serialize) -> Result<(SendStream, RecvStream)> {
        let (mut send, receive) = self.connection.open_bi().await.map_err(unreachable)?;
        let request = serde_json::to_vec(request).map_err(Error::internal)?;
        write(&mut send, &request, &[]).await?;
        Ok((send, receive))
    }

    /// The next call from the other side, or `None` once the connection ends.
    pub async fn next(&self) -> Option<Incoming> {
        loop {
            let (send, mut receive) = self.connection.accept_bi().await.ok()?;
            match timeout(Duration::from_secs(10), read_header(&mut receive)).await {
                Ok(Ok(header)) => return Some(Incoming { header, send, receive }),
                _ => continue,
            }
        }
    }
}

impl Incoming {
    pub async fn reply(mut self, result: Result<impl Serialize>, body: &[u8]) {
        let result = result.map_err(Wire::from);
        let Ok(header) = serde_json::to_vec(&result) else { return };
        if write(&mut self.send, &header, body).await.is_ok() {
            let _ = self.send.finish();
            // Dropping the stream too early could lose the end of the answer.
            let _ = timeout(Duration::from_secs(10), self.send.stopped()).await;
        }
    }
}

/// An error on its way between servers.
#[derive(serde::Serialize, serde::Deserialize)]
struct Wire {
    status: u16,
    code: String,
    message: String,
}

impl From<Error> for Wire {
    fn from(e: Error) -> Self {
        let (status, code) = e.status_and_code();
        if status == 500 {
            tracing::error!(error = %e, "a call from another server failed");
        }
        Self { status, code: code.to_owned(), message: e.to_string() }
    }
}

impl From<Wire> for Error {
    fn from(w: Wire) -> Self {
        Self::Remote { status: w.status, code: w.code, message: w.message }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(name: &str) -> Identity {
        let dir = std::env::temp_dir().join(format!("rm-net-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let i = Identity::load_or_create(&dir.join(name)).unwrap();
        let again = Identity::load_or_create(&dir.join(name)).unwrap();
        assert_eq!(i.fingerprint, again.fingerprint);
        std::fs::remove_dir_all(dir).unwrap();
        i
    }

    #[tokio::test]
    async fn servers_talk_only_to_who_they_expect() {
        let any = "127.0.0.1:0".parse().unwrap();
        let (a, b) =
            (Net::bind(any, identity("a")).unwrap(), Net::bind(any, identity("b")).unwrap());
        let address = b.endpoint.local_addr().unwrap().to_string();
        let (b2, from) = (b.clone(), a.fingerprint());
        tokio::spawn(async move {
            b2.accept(|link: Link| async move {
                assert_eq!(link.peer, from);
                while let Some(call) = link.next().await {
                    let n: u32 = serde_json::from_slice(&call.header).unwrap();
                    let result = if n == 0 {
                        Err(Error::forbidden("no_zero", "zero is not welcome"))
                    } else {
                        Ok(n + 1)
                    };
                    call.reply(result, &[7; 3]).await;
                }
            })
            .await;
        });
        let second = Duration::from_secs(1);
        let link = a.connect(&address, b.fingerprint()).await.unwrap();
        assert_eq!(link.call_with_body::<u32>(&4, second).await.unwrap(), (5, vec![7; 3]));
        let e = link.call::<u32>(&0, second).await.unwrap_err();
        assert_eq!(e.status_and_code(), (403, "no_zero"));
        assert!(a.connect(&address, a.fingerprint()).await.is_err());
        b.close().await;
        assert!(link.call::<u32>(&4, second).await.is_err());
    }
}
