//! Active checks use workload credentials, never the setup identity.
use crate::{
    Failure, Result,
    engine::{self, Engine, Kind},
    lab::Lab,
    write_json,
};
use db_client::ClientError;
use serde_json::json;
pub fn check(lab: &Lab) -> Result<()> {
    if lab.kind == Kind::Unified {
        let status = crate::lab::docker(&["exec", &lab.name, "cat", "/proc/1/status"])?;
        let ids = status
            .lines()
            .find(|line| line.starts_with("Uid:"))
            .ok_or_else(|| Failure::invalid("server UID unavailable"))?;
        if !ids.split_whitespace().skip(1).all(|uid| uid == "65532") {
            return Err(Failure::invalid(
                "Unified DB benchmark server must run unprivileged",
            ));
        }
    }
    let mut client = engine::connect(lab.kind, &lab.bench)?;
    let denied = match &mut client {
        Engine::Unified(c) => matches!(
            c.sql(
                None,
                "CREATE TABLE bench_admin_probe (id INTEGER PRIMARY KEY)",
                vec![]
            ),
            Err(ClientError::Database(db_core::Error::Denied))
        ),
        Engine::Postgres(c) => c
            .query("CREATE TABLE bench_admin_probe (id INTEGER PRIMARY KEY)")
            .is_err_and(|e| e.message == "PostgreSQL permission denied"),
        Engine::Redis(c) => c
            .command(&["CONFIG", "SET", "timeout", "0"])
            .is_err_and(|e| e.message == "Redis permission denied"),
        Engine::Elastic(http) => http
            .json(
                "PUT",
                "/docs/_settings",
                &json!({"index":{"refresh_interval":"1s"}}),
            )
            .is_err_and(|e| e.message.starts_with("HTTP status 403;")),
        Engine::Meili(http) => http
            .json(
                "PATCH",
                "/indexes/docs/settings",
                &json!({"filterableAttributes":["category"]}),
            )
            .is_err_and(|e| e.message.starts_with("HTTP status 403;")),
    };
    if !denied {
        return Err(Failure::invalid(
            "workload identity did not demonstrably reject an administrative operation",
        ));
    }
    write_json(
        &lab.directory.join("workload-authorization.json"),
        &json!({"status":"passed","engine":lab.kind.name(),"workload_admin_operation_denied":true,"transport":if lab.bench.plaintext{"authenticated plaintext overhead track"}else{"verified TLS"},"tenant_security_equivalence":if lab.kind==Kind::Unified{"core tenant and object grants; broader isolation covered by core/server tests"}else{"not equivalent to Unified DB tenant/provenance model"}}),
    )
}
