fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("the window description (ui/app.slint) has an error");

    // Windows: the firefly as hotaru.exe's icon (Explorer, taskbar, shortcuts, Settings > Apps)
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=packaging/windows/hotaru.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("packaging/windows/hotaru.ico");
        res.set("ProductName", "hotaru");
        res.set("FileDescription", "hotaru");
        res.compile().expect("could not embed the icon (needs the Windows SDK's rc.exe)");
    }
}
