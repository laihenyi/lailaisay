use lailaisay_stt::{whisper::WhisperCppTranscriber, worker_protocol};

fn main() {
    worker_protocol::serve(|model| {
        let mut params = whisper_rs::WhisperContextParameters::default();
        params.use_gpu = false;
        #[cfg(feature = "vulkan")]
        let device = {
            let (index, name) = lailaisay_stt::gpu_probe::detect_gpu()?;
            // Pin GGML's visible list to the physical device actually inspected.
            // Set before initializing whisper.cpp, before the decoder starts any native threads.
            std::env::set_var("GGML_VK_VISIBLE_DEVICES", index.to_string());
            params.use_gpu = true;
            params.gpu_device = 0;
            format!("GPU · Vulkan · {name}")
        };
        #[cfg(not(feature = "vulkan"))]
        let device = "CPU".to_owned();
        eprintln!("[lailaisay-worker] selected {device}");
        let stt = WhisperCppTranscriber::load_with_parameters(model, params)?;
        Ok((stt, device))
    });
}
