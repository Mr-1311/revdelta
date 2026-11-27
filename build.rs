//! Gives the Windows exe its icon and the name Windows shows for it (Task
//! Manager, the taskbar, a file's properties): without them it is a
//! nameless program with the generic icon. Other desktops get theirs from
//! the bundle (macOS) or the .desktop file (Linux).

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=assets/RevDelta.ico");
    // A build script runs on the machine that builds: what counts is the
    // target, not the host.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut resource = winresource::WindowsResource::new();
    // `script/make-icon-windows.ps1` makes it from the PNG.
    resource.set_icon("assets/RevDelta.ico");
    // What Task Manager and the taskbar call the app; the version comes
    // from Cargo.toml.
    resource.set("FileDescription", "RevDelta");
    resource.set("ProductName", "RevDelta");
    resource.set("OriginalFilename", "revdelta.exe");
    resource.set("LegalCopyright", "Copyright (c) 2026 Metin Ur. MIT License.");
    if let Err(err) = resource.compile() {
        panic!("could not embed the Windows icon (is the Windows SDK installed?): {err}");
    }
}
