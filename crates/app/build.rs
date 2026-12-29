//! Compiles the interface, and gives the Windows program its icon.

use slint_build::{CompilerConfiguration, EmbedResourcesKind};

fn main() {
    let config = CompilerConfiguration::new().embed_resources(EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/app.slint", config).expect("the interface has a mistake");

    println!("cargo:rerun-if-changed=assets/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("assets/icon.ico")
            .set("ProductName", "Oxihaul")
            .set("FileDescription", "Oxihaul")
            .set("LegalCopyright", "Copyright © 2026 ItsGaiJ")
            .compile()
            .expect("the icon can't be added to the program");
    }
}
