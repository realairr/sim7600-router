fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // Load imported DLLs from System32 only. A file planted next to the
    // downloaded program would otherwise run with administrator rights.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    }
}
