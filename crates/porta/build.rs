fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into()).embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/main.slint", config).expect("the interface compiles");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // Icon and version shown by Explorer. Needs a resource compiler, so it is not fatal.
        if let Err(e) = winresource::WindowsResource::new().set_icon("assets/porta.ico").compile() {
            println!("cargo:warning=no Windows icon: {e}");
        }
    }
}
