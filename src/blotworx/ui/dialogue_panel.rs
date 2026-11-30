//! Authentic native Rust recreation of the original EM1 dialogue box using retail assets.
pub(super) fn draw(
    ui: &egui::Ui,
    speaker: &str,
    text: &str,
    choices: Option<&[String]>,
    selected: &mut usize,
    pad_edges: u16,
) -> Option<usize> {
    draw_with_portrait(ui, speaker, text, None, choices, selected, pad_edges)
}

pub(super) fn draw_with_portrait(
    ui: &egui::Ui,
    speaker: &str,
    text: &str,
    portrait: Option<&str>,
    choices: Option<&[String]>,
    selected: &mut usize,
    pad_edges: u16,
) -> Option<usize> {
    super::native_ui::draw_dialogue_box(ui, speaker, text, portrait, choices, selected, pad_edges)
}
