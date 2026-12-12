//! Static transcribe.cpp worker. Never link whisper.cpp into this executable.
use lailaisay_stt::{qwen::TranscribeCppTranscriber, worker_protocol, Transcriber};
use transcribe_cpp::Backend;

fn main() {
    worker_protocol::serve(|model| {
        #[cfg(feature = "cohere-vulkan")]
        let backend = {
            let (index, name) = lailaisay_stt::gpu_probe::detect_gpu()?;
            std::env::set_var("GGML_VK_VISIBLE_DEVICES", index.to_string());
            eprintln!("[lailaisay-worker] selected Vulkan device {name}");
            Backend::Vulkan
        };
        #[cfg(not(feature = "cohere-vulkan"))]
        let backend = Backend::Cpu;
        let decoder = TranscribeCppTranscriber::load_cohere(model, backend)?;
        let device = decoder.device_note().unwrap_or_default();
        Ok((decoder, device))
    });
}
