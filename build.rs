fn main() {
    // MSVC's default 1 MiB main stack overflows during CLI dispatch in debug
    // builds. Reserve 8 MiB for the executable only. Pages commit on demand.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        println!("cargo:rustc-link-arg-bin=claux=/STACK:8388608");
    }
}
