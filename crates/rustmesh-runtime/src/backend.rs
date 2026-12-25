use rustmesh_core::{
    ProjectId, Result, players, scripts,
    scripts::Manifest,
    storage::{self, Caller, ListFilter, Object, Op, Page, Written},
};
use serde_json::Value;
use sqlx::PgPool;
use std::pin::Pin;
use uuid::Uuid;

pub type Answer<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// Where scripts find their code and data: the database, or the main server from a node.
pub trait Backend: Send + Sync + 'static {
    fn script<'a>(&'a self, p: &'a ProjectId, version: i32) -> Answer<'a, (Vec<u8>, Manifest)>;
    fn get<'a>(
        &'a self,
        p: &'a ProjectId,
        owner: Option<Uuid>,
        collection: &'a str,
        key: &'a str,
    ) -> Answer<'a, Object>;
    fn list<'a>(&'a self, p: &'a ProjectId, filter: ListFilter) -> Answer<'a, Page>;
    fn apply<'a>(&'a self, p: &'a ProjectId, ops: Vec<Op>) -> Answer<'a, Vec<Written>>;
    fn player<'a>(&'a self, p: &'a ProjectId, id: Uuid) -> Answer<'a, Value>;
}

impl Backend for PgPool {
    fn script<'a>(&'a self, p: &'a ProjectId, version: i32) -> Answer<'a, (Vec<u8>, Manifest)> {
        Box::pin(scripts::load(self, p, version))
    }
    fn get<'a>(
        &'a self,
        p: &'a ProjectId,
        owner: Option<Uuid>,
        collection: &'a str,
        key: &'a str,
    ) -> Answer<'a, Object> {
        Box::pin(storage::get(self, p, Caller::Server, owner, collection, key))
    }
    fn list<'a>(&'a self, p: &'a ProjectId, filter: ListFilter) -> Answer<'a, Page> {
        Box::pin(async move { storage::list_for_server(self, p, &filter).await })
    }
    fn apply<'a>(&'a self, p: &'a ProjectId, ops: Vec<Op>) -> Answer<'a, Vec<Written>> {
        Box::pin(storage::apply(self, p, Caller::Server, ops))
    }
    fn player<'a>(&'a self, p: &'a ProjectId, id: Uuid) -> Answer<'a, Value> {
        Box::pin(async move { Ok(crate::user_json(&players::get(self, p, id).await?)) })
    }
}
