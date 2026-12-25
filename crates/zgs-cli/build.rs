fn main() {
    let mut res = winresource::WindowsResource::new();
    res.set("ProductName", "ZGSTokenBar CLI");
    res.set("FileDescription", "Command-line control for ZGSTokenBar");
    res.set("CompanyName", "ZeroGameStudio");
    res.set("LegalCopyright", "Copyright (c) ZeroGameStudio");
    let _ = res.compile();
}
