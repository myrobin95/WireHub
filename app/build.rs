fn main() {
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=assets/wirehub.rc");
        println!("cargo:rerun-if-changed=assets/wirehub.ico");
        embed_resource::compile_for("assets/wirehub.rc", ["wirehub"], embed_resource::NONE)
            .manifest_optional()
            .expect("failed to embed the WireHub Windows icon");
    }
}
