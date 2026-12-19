fn main() {
    // NVIDIA's static CUDA runtime asks for the static C runtime; everything else here uses the DLL one.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/NODEFAULTLIB:libcmt");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
