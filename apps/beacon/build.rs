fn main() {
    // Only Windows builds carry the icon resource and the WebView2 loader.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    embed_resource::compile("beacon.rc", embed_resource::NONE).manifest_optional().unwrap();

    // beacon.exe loads WebView2Loader.dll at start (assets/webview2/README.md): put the one
    // for this architecture next to it, in target/<profile>/.
    let arch = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        _ => "x64",
    };
    let src = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("assets/webview2").join(arch).join("WebView2Loader.dll");
    println!("cargo:rerun-if-changed={}", src.display());
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    // OUT_DIR is target/<profile>/build/beacon-<hash>/out, or .../build/beacon/<hash>/out
    // with newer Cargo: the profile directory is the parent of `build`.
    if let Some(profile_dir) = out.ancestors().find(|p| p.file_name().is_some_and(|n| n == "build")).and_then(|b| b.parent()) {
        if let Err(e) = std::fs::copy(&src, profile_dir.join("WebView2Loader.dll")) {
            println!("cargo:warning=could not copy WebView2Loader.dll: {e}");
        }
    }
}
