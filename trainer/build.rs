// Leave the speech server's dynamic library search path untouched. Only the
// optional training executable should use this installation of LibTorch.
fn main() {
    println!("cargo:rerun-if-env-changed=LIBTORCH");
    if let Some(dir) = std::env::var_os("LIBTORCH") {
        let lib = std::path::PathBuf::from(dir)
            .join("lib")
            .canonicalize()
            .expect("LIBTORCH must contain the LibTorch lib directory");
        println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lib.display());
    }
}
