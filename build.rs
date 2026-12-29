fn main() {
    for path in [
        "assets/region-capture.rc",
        "assets/region-capture.ico",
        "assets/recording.ico",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }
    embed_resource::compile(
        "assets/region-capture.rc",
        embed_resource::ParamsIncludeDirs(["assets"]),
    )
    .manifest_required()
    .expect("compile RegionCapture icon resources");
}
