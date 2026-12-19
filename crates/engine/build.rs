fn main() {
    // NVIDIA's static CUDA runtime asks for the static C runtime; everything else here uses the DLL one.
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if msvc && std::env::var_os("CARGO_FEATURE_CUDA").is_some() {
        println!("cargo:rustc-link-arg-bins=/NODEFAULTLIB:libcmt");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
