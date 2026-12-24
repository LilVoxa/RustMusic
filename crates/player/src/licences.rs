//! The licences that travel inside the program: RustMusic's own (MIT), and those of its
//! interface font, Inter (SIL Open Font License 1.1), of Flacora and of the liquid glass. The
//! releases are single files with nothing beside them, so `rustmusic --licences` prints them
//! and the settings show them.

/// RustMusic's licence, the `LICENSE` file of the repository.
pub const PROJECT: &str = include_str!("../../../LICENSE");
/// The licence of the Inter font, which is built into the program.
pub const FONT: &str = include_str!("../../../assets/fonts/Inter-LICENSE.txt");
/// Flacora is incorporated as a library for the download center.
pub const FLACORA: &str = include_str!("../../../assets/Flacora-LICENSE.txt");
/// The licence of the crate that draws the glass.
pub const GLASS: &str = include_str!("../../../assets/liquid-rust-LICENSE.txt");

/// The heading over RustMusic's licence.
pub const PROJECT_HEADING: &str = "RustMusic";
/// The heading over the font's licence.
pub const FONT_HEADING: &str = "Inter, the interface font";
/// The heading over Flacora's licence.
pub const FLACORA_HEADING: &str = "Flacora, the download center";
/// The heading over the licence of the glass.
pub const GLASS_HEADING: &str = "liquid-rust, the liquid glass";

/// Every licence with its heading.
pub const ALL: [(&str, &str); 4] = [
    (PROJECT_HEADING, PROJECT),
    (FONT_HEADING, FONT),
    (FLACORA_HEADING, FLACORA),
    (GLASS_HEADING, GLASS),
];

/// The licences, as `rustmusic --licences` prints them.
pub fn text() -> String {
    let parts = ALL.map(|(heading, text)| format!("{heading}\n\n{}\n", text.trim_end()));
    parts.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_licences_are_built_in() {
        assert!(PROJECT.starts_with("MIT License"));
        assert!(FONT.contains("SIL OPEN FONT LICENSE Version 1.1"));
        assert!(GLASS.contains("MIT License"));
        let text = text();
        for (heading, licence) in ALL {
            assert!(text.contains(heading) && text.contains(licence.trim_end()));
        }
        assert!(text.find("MIT License") < text.find("SIL OPEN FONT LICENSE"));
    }
}
