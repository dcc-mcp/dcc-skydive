fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-changed=assets/app.ico");
    winresource::WindowsResource::new()
        .set_icon("assets/app.ico")
        .set("ProductName", "DCC Buddy")
        .set("FileDescription", "DCC Buddy Voice")
        .compile()
        .expect("compile DCC Buddy window resources");
}
