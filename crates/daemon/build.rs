fn main() {
    println!("cargo:rerun-if-env-changed=CARGO_CFG_TARGET_OS");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        // This belongs to the final executable, not a library build script:
        // dependency rustc-link-arg metadata is not a substitute for a binary rpath.
        println!("cargo:rustc-link-arg-bin=semwrightd=-Wl,-rpath,@executable_path/../Frameworks");
    }
    println!("cargo:rerun-if-env-changed=CARGO_CFG_TARGET_ENV");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        // The approval window uses TaskDialogIndirect, which only Common Controls 6 provides.
        // Without this dependency the window reports Unavailable and approvals fail closed.
        println!("cargo:rustc-link-arg-bin=semwrightd=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bin=semwrightd=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
        );
    }
}
