fn main() {
    println!("cargo:rerun-if-changed=../../assets/icon.ico");
    println!("cargo:rerun-if-changed=../../assets/app.manifest");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("../../assets/icon.ico");
    res.set_manifest_file("../../assets/app.manifest");
    res.set("ProductName", "ZGSTokenBar");
    res.set("FileDescription", "Native Windows AI token speed & quota bar");
    res.set("CompanyName", "ZeroGameStudio");
    res.set("LegalCopyright", "Copyright (c) ZeroGameStudio");
    res.compile()
        .expect("compile Windows application resources");
}
