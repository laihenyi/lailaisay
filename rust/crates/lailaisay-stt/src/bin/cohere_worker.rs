//! Static transcribe.cpp worker. Never link whisper.cpp into this executable.
use lailaisay_stt::{qwen::TranscribeCppTranscriber, worker_protocol};
use transcribe_cpp::Backend;

fn main() {
    worker_protocol::serve(|model| {
        let mode = if lailaisay_core::paths::is_cohere_nano_q8(model) {
            "極速模式（Nano Q8）"
        } else {
            "準確模式（完整 Q8）"
        };
        #[cfg(feature = "cohere-vulkan")]
        let (backend, device) = {
            let (index, name) = lailaisay_stt::gpu_probe::detect_gpu()?;
            std::env::set_var("GGML_VK_VISIBLE_DEVICES", index.to_string());
            eprintln!("[lailaisay-worker] selected Vulkan device {name}");
            (Backend::Vulkan, format!("{mode} · {name}"))
        };
        #[cfg(not(feature = "cohere-vulkan"))]
        let (backend, device) = (Backend::Cpu, mode.to_owned());
        let decoder = TranscribeCppTranscriber::load_cohere(model, backend)?;
        Ok((decoder, device))
    });
}
