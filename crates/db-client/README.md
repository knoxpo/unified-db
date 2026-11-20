# Rust SDK

The synchronous SDK uses the core's typed native protocol over mutual TLS. It shares no database storage and never receives a capability to bypass core policies.

```rust,no_run
use db_client::{Client, ClientConfig};
use db_core::{Value, wire::Operation};

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut client = Client::connect(&ClientConfig {
        address: "127.0.0.1:6432".into(),
        server_name: "localhost".into(),
        ca_cert: "/etc/unified-db/server-ca.pem".into(),
        client_cert: "/etc/unified-db/client.pem".into(),
        client_key: "/etc/unified-db/client.key".into(),
        timeout_ms: 30_000,
    })?;
    let tx = client.begin()?;
    let result = client.sql(Some(tx), "SELECT id FROM products WHERE id = $1", vec![Value::Text("product-1".into())])?;
    println!("{result:?}");
    client.rollback(tx)?;
    let status = client.execute(None, "status-1", Operation::Status)?;
    println!("{status:?}");
    Ok(())
}
```

Use `execute` for all native operations and stable application-generated IDs for retryable writes. `request_id()` is a convenience for fresh operations; retain its result if a response is lost. Automatic retries are deliberately absent because routines and workflows may not be retry-safe. A transport/framing error poisons the connection; reconnect and reconcile the retained request ID.

`begin`, `commit`, `rollback`, `sql`, `range`, `atomic_batch`, and `cancel` cover common operations. A separate connection with the same authenticated principal and tenant can cancel an explicit transaction while its original connection is busy.

`ingest_chunks(table, rows, ingest_id, start_offset, chunk_rows)` returns a pull-based iterator. It buffers at most 1000 rows and 8 MiB of row encoding per chunk, submits one atomic transaction per pull, and yields its start offset, row count, and receipt. Store each receipt before requesting another chunk. Use the same input, row limit, stable ingestion ID, and offset when replaying; changing chunk boundaries changes the request digest and is rejected while the original receipt remains retained. A failed chunk stops the iterator. `cancel()` prevents future chunks and preserves completed work.

Range bounds are inclusive-start/exclusive-end. Results are bounded by the server's frame and row limits. Hold an explicit transaction when multiple pulls must share a snapshot. The protocol does not advertise reconnect-resumable result cursors.

Returned data crosses the application trust boundary. The server cannot track an application's decision to send previously read volatile data back as a fresh durable write. Database-managed expressions and routines retain provenance inside the core.
