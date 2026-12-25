//! Saved data, with the server's permissions: scripts can read and change everything in
//! their project. What they write, players cannot alter unless you choose [`Write::Owner`].
use crate::{Error, Result, host};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner<'a> {
    /// The project's own data, such as a shop.
    Project,
    /// The data of the player with this id.
    Player(&'a str),
}

impl<'a> Owner<'a> {
    fn id(self) -> Option<&'a str> {
        match self {
            Self::Project => None,
            Self::Player(id) => Some(id),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Read {
    Owner,
    Public,
    Server,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Write {
    Owner,
    Server,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Object<T = Value> {
    pub collection: String,
    pub key: String,
    pub owner: Option<String>,
    pub value: T,
    pub read: Read,
    /// Trust the value only if this is [`Write::Server`].
    pub write: Write,
    pub version: i64,
}

/// One change of a [`batch`].
#[derive(Debug, Clone)]
pub struct Op(Value);

impl Op {
    pub fn set<T: Serialize>(owner: Owner, collection: &str, key: &str, value: &T) -> Result<Self> {
        Ok(Self(json!({
            "op": "set", "owner": owner.id(), "collection": collection, "key": key,
            "value": serde_json::to_value(value)?,
        })))
    }

    pub fn delete(owner: Owner, collection: &str, key: &str) -> Self {
        Self(json!({ "op": "delete", "owner": owner.id(), "collection": collection, "key": key }))
    }

    /// Who can see it. Unless you say otherwise, only its owner.
    pub fn read(mut self, read: Read) -> Self {
        self.0["read"] = json!(read);
        self
    }

    /// Who can change it. Unless you say otherwise, only the server.
    pub fn write(mut self, write: Write) -> Self {
        self.0["write"] = json!(write);
        self
    }

    /// Only if this is still the version; `0` means it must not exist.
    pub fn if_version(mut self, version: i64) -> Self {
        self.0["if_version"] = json!(version);
        self
    }
}

pub fn get<T: DeserializeOwned>(owner: Owner, collection: &str, key: &str) -> Result<Option<T>> {
    Ok(get_object(owner, collection, key)?.map(|o| o.value))
}

/// With its version and permissions.
pub fn get_object<T: DeserializeOwned>(
    owner: Owner,
    collection: &str,
    key: &str,
) -> Result<Option<Object<T>>> {
    let found = host::storage_get(owner.id(), collection, key)?;
    Ok(found.map(|o| serde_json::from_str(&o)).transpose()?)
}

pub fn set<T: Serialize>(owner: Owner, collection: &str, key: &str, value: &T) -> Result<()> {
    batch([Op::set(owner, collection, key, value)?])
}

pub fn delete(owner: Owner, collection: &str, key: &str) -> Result<()> {
    batch([Op::delete(owner, collection, key)])
}

/// Applies up to 100 changes, all or none.
pub fn batch(operations: impl IntoIterator<Item = Op>) -> Result<()> {
    let operations: Vec<Value> = operations.into_iter().map(|o| o.0).collect();
    host::storage_batch(&serde_json::to_string(&operations)?)?;
    Ok(())
}

/// Reads a value, changes it and saves it, starting again if someone else changed it in
/// between. The safe way to add to a number:
/// `storage::update(owner, "server_wallet", "coins", |c: &mut u32| { *c += 10; Ok(()) })`.
/// Starts from the default value if there is none.
pub fn update<T: Serialize + DeserializeOwned + Default>(
    owner: Owner,
    collection: &str,
    key: &str,
    change: impl Fn(&mut T) -> Result<()>,
) -> Result<T> {
    let mut last = Error::new("version_conflict", "the object keeps changing");
    for _ in 0..10 {
        let (mut value, version) = match get_object::<T>(owner, collection, key)? {
            Some(o) => (o.value, o.version),
            None => (T::default(), 0),
        };
        change(&mut value)?;
        match batch([Op::set(owner, collection, key, &value)?.if_version(version)]) {
            Ok(()) => return Ok(value),
            Err(e) if e.code == "version_conflict" => last = e,
            Err(e) => return Err(e),
        }
    }
    Err(last)
}

/// Which objects to list. Everything left out matches.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Filter<'a> {
    /// A player's id, `"*"` for all players, or `None` for the project's data.
    pub owner: Option<&'a str>,
    pub collection: Option<&'a str>,
    /// JSON that the value must contain.
    pub contains: Option<Value>,
    /// The `next` of the previous page.
    pub before: Option<i64>,
    /// 1 to 100; 50 unless you say otherwise.
    pub limit: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Page<T = Value> {
    pub objects: Vec<Object<T>>,
    pub next: Option<i64>,
}

/// Most recently changed first.
pub fn list<T: DeserializeOwned>(filter: &Filter) -> Result<Page<T>> {
    Ok(serde_json::from_str(&host::storage_list(&serde_json::to_string(filter)?)?)?)
}
