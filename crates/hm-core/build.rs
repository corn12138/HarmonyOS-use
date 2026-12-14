fn main() {
    println!("cargo:rerun-if-changed=src/vision.m");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        cc::Build::new()
            .file("src/vision.m")
            .flag("-fobjc-arc")
            .compile("hm_vision");
        for name in ["Foundation", "CoreGraphics", "ImageIO", "Vision"] {
            println!("cargo:rustc-link-lib=framework={name}");
        }
    }
}
