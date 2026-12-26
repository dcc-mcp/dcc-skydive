fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN/lib");
        return;
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        // The signed bundle carries its pinned ONNX dylibs beside the client.
        println!("cargo:rustc-link-arg=-Wl,-rpath,@executable_path");
        return;
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-changed=assets/app.ico");
    winresource::WindowsResource::new()
        .set_icon("assets/app.ico")
        .set("ProductName", "DCC SkyDive")
        .set("FileDescription", "DCC SkyDive Voice")
        .compile()
        .expect("compile DCC SkyDive window resources");
}
