//! One [`Backend`] per engine: what the commands need of a live server. The pure half, what
//! the schema language may ask of an engine, is `udb_schema::dialect::Dialect`.
//!
//! A method is here only when both engines have it in the same shape, so a command can call
//! it without asking which engine it holds. A push is not: PostgreSQL's is one transaction
//! over the shared tables and each tenant's, with the cluster's steps around it
//! (`diff`, `introspect`, `cluster`); Redis's is a list of steps that are each safe to run
//! again, with the record written last (`redis_push`). Each keeps its own.
use crate::stats::Sample;
use crate::{Result, introspect, redis_push, stats};
use udb_schema::{Provider, Schema};

pub trait Backend {
    /// Refuses a server the datasource of `part` cannot be applied to: a major version it
    /// does not list, and whatever else the engine needs of the server before a push.
    fn check(&mut self, part: &Schema) -> Result<()>;
    /// What the server reports about itself, with what `part` declares of it.
    fn stats(&mut self, part: &Schema) -> Result<Sample>;
}

/// A PostgreSQL server, 17 or later: an older one is refused when it is connected to.
pub struct Postgres {
    pub client: postgres::Client,
    caps: introspect::Caps,
}
impl Postgres {
    pub fn connect(url: &str) -> Result<Self> {
        let mut client = introspect::connect(url)?;
        let caps = introspect::caps(&mut client)?;
        Ok(Self { client, caps })
    }
}
impl Backend for Postgres {
    fn check(&mut self, part: &Schema) -> Result<()> {
        introspect::check_version(part, &self.caps)
    }
    fn stats(&mut self, part: &Schema) -> Result<Sample> {
        let declared = crate::cluster::declared_of(part)?;
        stats::postgres(&mut self.client, declared.as_ref())
            .map(|s| Sample::Postgresql(Box::new(s)))
    }
}

/// A Redis server.
pub struct Redis(pub crate::redis::Redis);
impl Redis {
    pub fn connect(url: &str) -> Result<Self> {
        crate::redis::Redis::connect(url).map(Self)
    }
}
impl Backend for Redis {
    fn check(&mut self, part: &Schema) -> Result<()> {
        redis_push::check(&mut self.0, part)
    }
    fn stats(&mut self, _: &Schema) -> Result<Sample> {
        stats::redis(&mut self.0).map(Sample::Redis)
    }
}

/// Connects to a server of `provider` at `url`. Every engine is named.
pub fn connect(provider: Provider, url: &str) -> Result<Box<dyn Backend>> {
    Ok(match provider {
        Provider::Postgresql => Box::new(Postgres::connect(url)?),
        Provider::Redis => Box::new(Redis::connect(url)?),
    })
}
