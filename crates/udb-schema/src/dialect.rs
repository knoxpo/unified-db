//! One [`Dialect`] per engine: what the schema language may ask of it. Pure: no connection
//! is made here, so the parser, the language server and the generators all read it. What a
//! command needs of a live server is `udb::backend::Backend`.
//!
//! A method is here only when every engine has an answer of its own for it. What one engine
//! alone has (partitions, tenants, a `cluster` block, the function library) stays in that
//! engine's modules, behind a capability of [`Caps`] that the others refuse by name.
use crate::Provider;
use crate::caps::Caps;
use crate::ir::{Model, Schema};
use crate::logic::Routine;

pub trait Dialect: Sync {
    fn provider(&self) -> Provider;
    /// What a datasource of this engine supports.
    fn caps(&self) -> Caps;
    /// The oldest major version the schema may name, an example of `version`, and what the
    /// server is called in a refusal.
    fn versions(&self) -> (u32, &'static str, &'static str);
    /// What `model` uses, within the capabilities, that the engine cannot hold exactly;
    /// the words that follow ``model `Name`: ``.
    fn check_model(&self, schema: &Schema, source: &str, model: &Model) -> Result<(), String>;
    /// What a function or procedure over this engine's models may not do; `all` is every
    /// routine of the same datasource, for what it calls.
    fn check_routine(
        &self,
        schema: &Schema,
        source: &str,
        routine: &Routine,
        all: &[&Routine],
    ) -> Result<(), String>;
}

pub struct Postgresql;
pub struct Redis;

impl Dialect for Postgresql {
    fn provider(&self) -> Provider {
        Provider::Postgresql
    }
    fn caps(&self) -> Caps {
        crate::caps::POSTGRESQL
    }
    fn versions(&self) -> (u32, &'static str, &'static str) {
        (17, "17, 19", "PostgreSQL")
    }
    // The database checks a model and a routine when they are pushed: what it would refuse
    // is not known better here.
    fn check_model(&self, _: &Schema, _: &str, _: &Model) -> Result<(), String> {
        Ok(())
    }
    fn check_routine(
        &self,
        _: &Schema,
        _: &str,
        _: &Routine,
        _: &[&Routine],
    ) -> Result<(), String> {
        Ok(())
    }
}

impl Dialect for Redis {
    fn provider(&self) -> Provider {
        Provider::Redis
    }
    fn caps(&self) -> Caps {
        crate::caps::REDIS
    }
    fn versions(&self) -> (u32, &'static str, &'static str) {
        (7, "7, 8", "Redis")
    }
    fn check_model(&self, schema: &Schema, source: &str, model: &Model) -> Result<(), String> {
        crate::redis::check_model(schema, source, model)
    }
    fn check_routine(
        &self,
        schema: &Schema,
        source: &str,
        routine: &Routine,
        all: &[&Routine],
    ) -> Result<(), String> {
        crate::redis::check_routine(schema, source, routine, all)
    }
}

/// The dialect of `provider`. Every engine is named: a new one is a variant, an arm here,
/// and whatever the compiler then lists.
pub fn of(provider: Provider) -> &'static dyn Dialect {
    match provider {
        Provider::Postgresql => &Postgresql,
        Provider::Redis => &Redis,
    }
}
