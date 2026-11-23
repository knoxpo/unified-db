#[cfg(target_env = "musl")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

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
        eprintln!("unified-db: {error}");
        std::process::exit(1);
    }
}
