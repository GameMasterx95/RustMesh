FROM node:24-alpine AS console
WORKDIR /src/console
RUN npm install -g pnpm@12
COPY console/package.json console/pnpm-lock.yaml ./
RUN --mount=type=cache,target=/pnpm-store pnpm install --frozen-lockfile --store-dir /pnpm-store
COPY console ./
RUN pnpm build

FROM rust:1-trixie AS server
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY clients/rust clients/rust
COPY migrations migrations
COPY --from=console /src/console/dist console/dist
# The cache mount is not part of the image, so the binary is copied out of it.
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/src/target \
    cargo build --release --locked --bin rustmesh && cp target/release/rustmesh /rustmesh

FROM debian:trixie-slim
RUN useradd --system --uid 10001 rustmesh && install -d -o rustmesh -m 700 /data
COPY --from=server /rustmesh /usr/local/bin/rustmesh
USER rustmesh
ENV RUSTMESH_DATA_DIR=/data
VOLUME /data
EXPOSE 7400 7401 7402/udp
HEALTHCHECK --interval=10s --timeout=5s --start-period=40s CMD ["rustmesh", "healthcheck"]
ENTRYPOINT ["rustmesh"]
CMD ["serve"]
