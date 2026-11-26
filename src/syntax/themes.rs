use crate::render::style::Color;

pub fn color(capture: &str) -> Color {
    Color::Indexed(match capture.split('.').next().unwrap_or(capture) {
        "comment" => 244,
        "string" | "character" | "escape" => 114,
        "keyword" | "operator" => 176,
        "function" | "method" => 81,
        "type" | "constructor" => 179,
        "constant" | "number" | "boolean" => 215,
        "property" | "attribute" => 153,
        _ => return Color::Reset,
    })
}
