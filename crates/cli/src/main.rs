//! Thin CLI entrypoint for `soro`.

use ctl_core::prelude::ExitCode;
#[cfg(target_env = "musl")]
use mimalloc::MiMalloc;

#[cfg(target_env = "musl")]
#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

fn main() -> ExitCode {
    soro::run()
}
