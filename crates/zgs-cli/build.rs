fn main() {
    println!("cargo:rerun-if-changed=../../assets/app.manifest");
    let mut res = winresource::WindowsResource::new();
    res.set_manifest_file("../../assets/app.manifest");
    res.set("ProductName", "ZGSTokenBar CLI");
    res.set("FileDescription", "Command-line control for ZGSTokenBar");
    res.set("CompanyName", "ZeroGameStudio");
    res.set("LegalCopyright", "Copyright (c) ZeroGameStudio");
    res.compile()
        .expect("Failed to compile Windows resources for zgs-cli");
}
