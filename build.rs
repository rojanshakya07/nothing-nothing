//! Gives the exe its icon.

fn main() {
    println!("cargo:rerun-if-changed=resources");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_resource::compile("resources/launcher.rc", embed_resource::ParamsIncludeDirs(["resources"]))
            .manifest_required()
            .unwrap();
    }
}
