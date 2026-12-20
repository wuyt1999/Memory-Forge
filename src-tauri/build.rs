fn main() {
    #[cfg(feature = "ssh-live")]
    {
        println!("cargo:rerun-if-env-changed=MF_SSH_WORKER");
        let image = std::env::var("MF_SSH_WORKER").expect("Missing candidate worker");
        println!("cargo:rerun-if-changed={image}");
        assert!(std::path::Path::new(&image).is_absolute());
        let result = std::process::Command::new(image).arg("--identity").output().unwrap();
        assert_eq!(result.status.code(), Some(46), "Wrong candidate worker");
    }
    // tauri-winres takes the textual FileVersion and ProductVersion from
    // Cargo, independent of the numeric version in the merged Tauri config.
    #[cfg(all(windows, feature = "personal"))]
    std::env::set_var("CARGO_PKG_VERSION", "0.1.0-beta.2");
    tauri_build::build()
}
