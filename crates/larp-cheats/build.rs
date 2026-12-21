//! Compiles `src/guard.c` (MSVC SEH `__try` / `__except` wrappers around title calls and reads).

fn main() {
    println!("cargo:rerun-if-changed=src/guard.c");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    cc::Build::new().file("src/guard.c").compile("larp_cheats_guard");
}
