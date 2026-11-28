//! Small helpers shared by the video and audio code.

use gst::prelude::*;
use gstreamer as gst;

/// Set an element option only if this GStreamer version has it, so one build works across versions.
pub fn set_if_supported(element: &gst::Element, name: &str, value: &str) {
    let Some(pspec) = element.find_property(name) else {
        println!("  note: {} has no '{name}' option, skipped", element.name());
        return;
    };
    match gst::glib::Value::deserialize(value, pspec.value_type()) {
        Ok(v) => element.set_property_from_value(name, &v),
        Err(_) => println!("  note: {} rejected {name}={value}, skipped", element.name()),
    }
}

/// Ctrl+C sends end-of-stream, so files are finalized and the pipeline stops cleanly.
pub fn install_ctrl_c(pipeline: &gst::Pipeline) {
    let p = pipeline.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            p.send_event(gst::event::Eos::new());
        }
    });
}
