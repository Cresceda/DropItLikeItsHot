fn main() {
    println!("cargo:rustc-link-arg-cdylib=/DELAYLOAD:dilih-probe-delayed.dll");
    println!("cargo:rustc-link-lib=delayimp");
}
