//! Embed the icon and version information (product name, version, publisher)
//! into the Windows executables. Code signing services and the Microsoft Store
//! read these, and Windows shows them in file Properties and Task Manager.
fn main() {
    println!("cargo:rerun-if-changed=assets/netpulse.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/netpulse.ico")
        .set("ProductName", "NetPulse")
        .set("FileDescription", "NetPulse internet connection monitor")
        .set("CompanyName", "NetPulse (open source)")
        .set("LegalCopyright", "MIT License");
    if let Err(e) = res.compile() {
        panic!("could not embed Windows resources: {e}");
    }
}
