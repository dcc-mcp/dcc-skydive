fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");
    winresource::WindowsResource::new()
        .set_icon("assets/app.ico")
        .set("ProductName", "DCC Buddy")
        .set("FileDescription", "DCC Buddy Voice")
        .compile()
        .expect("compile DCC Buddy window resources");
}
