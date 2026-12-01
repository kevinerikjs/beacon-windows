fn main() {
    // Only Windows builds carry the icon resource.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("beacon.rc", embed_resource::NONE).manifest_optional().unwrap();
    }
}
