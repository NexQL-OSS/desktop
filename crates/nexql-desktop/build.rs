//! Puts the app icon and version details in the Windows program. Does nothing
//! for other targets.

fn main() {
    println!("cargo:rerun-if-changed=windows.rc");
    println!("cargo:rerun-if-changed=../../packaging/icons/nexql-desktop.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let part = |name: &str| std::env::var(format!("CARGO_PKG_VERSION_{name}")).unwrap_or_default();
    let numbers = format!(
        "VERSION_NUMBERS={},{},{},0",
        part("MAJOR"),
        part("MINOR"),
        part("PATCH")
    );
    let text = format!("VERSION_TEXT=\"{}\"", env!("CARGO_PKG_VERSION"));
    embed_resource::compile("windows.rc", [numbers, text])
        .manifest_required()
        .expect("the Windows icon is embedded");
}
