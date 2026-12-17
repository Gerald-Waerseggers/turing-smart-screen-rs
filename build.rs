//! Embeds the icon in the executables. Skipped when no Windows resource compiler is installed:
//! the executables then have the generic icon, and the settings window still sets its own.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.rc");
    println!("cargo:rerun-if-changed=assets/turing-screen.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let bins = ["turing-screen", "turing-screen-bg", "turing-screen-settings"];
        if let Err(e) = embed_resource::compile_for("assets/icon.rc", bins, embed_resource::NONE).manifest_optional() {
            println!("cargo:warning=executables built without their icon: {e}");
        }
    }
}
