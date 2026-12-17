fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let panel = "src/overlay/macos/settings.m";
        println!("cargo:rerun-if-changed={panel}");
        println!("cargo:rustc-link-lib=framework=Security");
        let mut build = cc::Build::new();
        if std::env::var_os("MACOSX_DEPLOYMENT_TARGET").is_none() {
            build.env("MACOSX_DEPLOYMENT_TARGET", "11.0");
        }
        build
            .file(panel)
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .compile("deskdive_settings");
        println!("cargo:rustc-link-lib=framework=Foundation");
        println!("cargo:rustc-link-arg=-fapple-link-rtlib");
    }
}
