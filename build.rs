fn main() {
    #[cfg(target_os = "windows")]
    {
        println!("cargo:rerun-if-changed=resources/app.rc");
        println!("cargo:rerun-if-changed=resources/slimvid.ico");
        println!("cargo:rerun-if-env-changed=CARGO_FEATURE_OFFLINE");

        let rc_path = if std::env::var("CARGO_FEATURE_OFFLINE").is_ok() {
            let out_dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
            let rc_src = std::fs::read_to_string("resources/app.rc").unwrap();
            let rc_patched = rc_src
                .replace(
                    r#"VALUE "CompanyName", "deku""#,
                    r#"VALUE "CompanyName", "Local Tools""#,
                )
                .replace(
                    r#"VALUE "LegalCopyright", "Copyright (c) 2026 deku""#,
                    r#"VALUE "LegalCopyright", "MIT License""#,
                );
            let temp_rc = out_dir.join("app_offline.rc");
            let temp_ico = out_dir.join("slimvid.ico");
            std::fs::copy("resources/slimvid.ico", &temp_ico).unwrap();
            std::fs::write(&temp_rc, rc_patched).unwrap();
            temp_rc
        } else {
            std::path::PathBuf::from("resources/app.rc")
        };

        embed_resource::compile(rc_path, embed_resource::NONE)
            .manifest_optional()
            .unwrap();
    }
}
