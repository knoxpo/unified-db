#[cfg(target_env = "musl")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

use db_schema::cli::{Style, UsageError};

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let result = if args.first().is_some_and(|arg| {
        matches!(
            arg.as_str(),
            "_studio-request" | "_studio-session" | "_studio-profiles"
        )
    }) {
        db_admin::run(&args)
    } else {
        db_admin::local::run(&args)
    };
    if let Err(error) = result {
        let style = Style::for_stderr();
        // A wrong command line exits 2; a command that ran and failed exits 1.
        if let Some(usage) = error.downcast_ref::<UsageError>() {
            eprint!(
                "{}",
                db_admin::local::APP.usage_error(&style, &usage.to_string())
            );
            std::process::exit(2);
        }
        eprintln!("{} {error}", style.error_label("unified-db:"));
        std::process::exit(1);
    }
}
