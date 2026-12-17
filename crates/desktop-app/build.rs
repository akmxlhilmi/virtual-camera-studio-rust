// Embeds assets/icon.ico so Explorer, shortcuts and the taskbar show the app icon.
fn main() {
    println!("cargo:rerun-if-changed=../../assets/icon.ico");
    embed_resource::compile("app.rc", embed_resource::NONE).manifest_optional().unwrap();
}
