//! End-to-end Windows catalog check. Outputs stay on the disposable CI runner.
#![cfg(all(windows, feature = "windows-cohere"))]

use lailaisay_app::models::{
    catalog_is_downloaded, download_catalog_model, COHERE_NANO_Q8, COHERE_Q8,
};
use std::path::PathBuf;

#[test]
#[ignore = "downloads the two real Q8 models for the Windows package smoke tests"]
fn download_and_verify_windows_cohere_models() {
    let models = PathBuf::from(std::env::var_os("RUNNER_TEMP").expect("requires runner temp"))
        .join("Cohere 語音測試");
    std::fs::create_dir(&models).unwrap();
    std::env::set_var("TOK_MODELS_DIR", &models);
    for entry in [COHERE_NANO_Q8, COHERE_Q8] {
        let path = download_catalog_model(entry.id).unwrap();
        assert_eq!(path, models.join(entry.filename));
        assert!(catalog_is_downloaded(&entry));
        println!(
            "Verified {} ({} bytes)",
            entry.id,
            path.metadata().unwrap().len()
        );
    }
}
