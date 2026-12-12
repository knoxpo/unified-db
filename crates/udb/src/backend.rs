//! One [`Backend`] per engine: what the commands need of a live server. The pure half, what
//! the schema language may ask of an engine, is `udb_schema::dialect::Dialect`.
//!
//! A command calls these without asking which engine it holds. What a push is differs
//! behind them: PostgreSQL's is one transaction over the shared tables and each tenant's,
//! with the cluster's steps around it; Redis's is a list of steps that are each safe to run
//! again, with the record written last (`crate::push`). What only one engine has is an
//! option the other does not read (tenants, `--no-cluster`), or a method it answers with
//! nothing to do (`settle`).
use crate::push::{self, Options};
use crate::stats::Sample;
use crate::{Result, introspect, redis_push, stats};
use udb_schema::{Provider, Schema};

pub trait Backend {
    /// Refuses a server the datasource of `part` cannot be applied to: a major version it
    /// does not list, and whatever else the engine needs of the server before a push.
    fn check(&mut self, part: &Schema) -> Result<()>;
    /// What the server reports about itself, with what `part` declares of it.
    fn stats(&mut self, part: &Schema) -> Result<Sample>;
    /// Prints what a push of `part` would run, in order, and what would refuse it or lose
    /// data. Changes nothing.
    fn diff(&mut self, part: &Schema, options: &Options) -> push::Result<()>;
    /// Makes the server match `part` and records it. Gives what is owed once every
    /// datasource of the schema is pushed, for `settle`; none when nothing is.
    fn push(&mut self, part: &Schema, options: &Options) -> push::Result<Option<Vec<String>>>;
    /// What a push left for the end, once every datasource's own push is made: a
    /// subscription needs the other datasource's tables and publication to be there.
    fn settle(&mut self, part: &Schema, options: &Options, owed: &[String]) -> push::Result<()>;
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
    fn diff(&mut self, schema: &Schema, options: &Options) -> push::Result<()> {
        let client = &mut self.client;
        // The cluster: which capability a push would apply and which only verify,
        // what would refuse it, and its steps. Nothing is changed.
        let cluster = match options.no_cluster {
            true => None,
            false => push::cluster_plan(client, schema, false)?,
        };
        let mut after = Vec::new();
        if let Some((modes, steps)) = cluster {
            let name = schema.datasource().map_or("", |d| d.name.as_str());
            println!("-- cluster {name}");
            for line in modes {
                println!("-- {line}");
            }
            for line in &steps.refused {
                eprintln!("cluster: a push would be refused: {line}");
            }
            for note in &steps.notes {
                eprintln!("note: {note}");
            }
            for step in &steps.outside {
                println!("{step}; -- before the transaction, recorded on its own");
            }
            after = steps.inside;
            let block = schema.datasource().and_then(|d| d.cluster.as_ref());
            for subscription in block.iter().flat_map(|c| &c.subscriptions) {
                if steps.subscribe.contains(&subscription.name) {
                    after.push(format!(
                        "CREATE SUBSCRIPTION {} CONNECTION env({}) PUBLICATION {}; -- after every datasource's transaction, recorded on its own",
                        crate::ident(&subscription.name),
                        subscription.connect_env.as_deref().unwrap_or_default(),
                        crate::ident(&subscription.publication)
                    ));
                }
            }
        }
        let live = introspect::state(client)?;
        for target in push::targets(client, options.tenants)? {
            if let Some(t) = &target {
                println!("-- tenant {t}");
            }
            let wanted = crate::desired_for(schema, target.as_deref())?;
            let plan = crate::diff::plan(&wanted, &live, false)?;
            for statement in &plan.statements {
                println!("{statement};");
            }
            for line in plan.destructive {
                eprintln!("data loss: {line}");
            }
            for note in plan.notes {
                eprintln!("note: {note}");
            }
        }
        for statement in &after {
            println!("{statement};");
        }
        Ok(())
    }
    fn push(&mut self, schema: &Schema, options: &Options) -> push::Result<Option<Vec<String>>> {
        let client = &mut self.client;
        let (prune, skip) = (options.prune, options.no_cluster);
        let targets = push::targets(client, options.tenants)?;
        // The cluster is verified before anything changes, and what cannot run in
        // a transaction runs before the schema's.
        let (inside, subscribe) = push::cluster_steps(client, schema, options.source, prune, skip)?;
        push::commit(
            client,
            schema,
            options.source,
            &targets,
            &inside,
            |wanted, live| {
                let plan = crate::diff::plan(wanted, live, prune)?;
                if !plan.destructive.is_empty() && !options.accept_data_loss {
                    return Err(format!(
                        "this push can lose data; pass --accept-data-loss to run it:\n  {}",
                        plan.destructive.join("\n  ")
                    )
                    .into());
                }
                Ok(plan)
            },
        )?;
        push::cluster_report(client, schema, skip)?;
        Ok((push::subscribes(schema) && !skip).then_some(subscribe))
    }
    fn settle(&mut self, part: &Schema, options: &Options, owed: &[String]) -> push::Result<()> {
        push::subscriptions(&mut self.client, part, options.source, owed)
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
    // A redis datasource has no tenants and no cluster block: those options are not read.
    fn diff(&mut self, part: &Schema, _: &Options) -> push::Result<()> {
        push::redis(&mut self.0, part, "", (false, false, true))
    }
    fn push(&mut self, part: &Schema, options: &Options) -> push::Result<Option<Vec<String>>> {
        let modes = (options.prune, options.accept_data_loss, false);
        push::redis(&mut self.0, part, options.source, modes)?;
        Ok(None)
    }
    fn settle(&mut self, _: &Schema, _: &Options, _: &[String]) -> push::Result<()> {
        Ok(())
    }
}

/// Connects to a server of `provider` at `url`. Every engine is named.
pub fn connect(provider: Provider, url: &str) -> Result<Box<dyn Backend>> {
    Ok(match provider {
        Provider::Postgresql => Box::new(Postgres::connect(url)?),
        Provider::Redis => Box::new(Redis::connect(url)?),
    })
}
