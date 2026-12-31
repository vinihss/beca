use slint::{Brush, Color};

/// Tipos de configuração visual/textos da voz (contrato entre beca-core e o motor em beca-voice).
#[derive(Clone, Debug, Default)]
pub struct VoiceUiTexts {
    pub status_recording: Option<String>,
    pub status_transcribing: Option<String>,
    pub status_responding: Option<String>,
    pub status_speaking: Option<String>,
}

/// Tema visual da voz — cores, raio, modo escuro.
/// Mantido em beca-ui como contrato de design system partilhado.
#[derive(Clone, Debug)]
pub struct VoiceTheme {
    pub background: String,
    pub text_main: String,
    pub card_bg: String,
    pub card_border: String,
    pub surface: String,
    pub surface_alt: String,
    pub border: String,
    pub text_strong: String,
    pub accent: String,
    pub accent_success: String,
    pub accent_danger: String,
    pub recording: String,
    pub radius: f32,
    pub dark_mode: bool,
}

impl Default for VoiceTheme {
    fn default() -> Self {
        Self {
            background: "#141218".into(),
            text_main: "#E6E0E9".into(),
            card_bg: "#211F26".into(),
            card_border: "#49454F".into(),
            surface: "#211F26".into(),
            surface_alt: "#2B2930".into(),
            border: "#49454F".into(),
            text_strong: "#E6E0E9".into(),
            accent: "#D0BCFF".into(),
            accent_success: "#4CAF50".into(),
            accent_danger: "#F2B8B5".into(),
            recording: "#F2B8B5".into(),
            radius: 12.0,
            dark_mode: true,
        }
    }
}

pub fn parse_color(hex: &str) -> Option<Color> {
    let h = hex.trim().trim_start_matches('#');
    match h.len() {
        6 => {
            let r = u8::from_str_radix(&h[0..2], 16).ok()?;
            let g = u8::from_str_radix(&h[2..4], 16).ok()?;
            let b = u8::from_str_radix(&h[4..6], 16).ok()?;
            Some(Color::from_rgb_u8(r, g, b))
        }
        8 => {
            let r = u8::from_str_radix(&h[0..2], 16).ok()?;
            let g = u8::from_str_radix(&h[2..4], 16).ok()?;
            let b = u8::from_str_radix(&h[4..6], 16).ok()?;
            let a = u8::from_str_radix(&h[6..8], 16).ok()?;
            Some(Color::from_argb_u8(a, r, g, b))
        }
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ThemeTokens {
    pub dark_mode: bool,
    pub radius: f32,
    pub background: Color,
    pub text_main: Color,
    pub card_bg: Color,
    pub card_border: Color,
    pub surface: Brush,
    pub surface_alt: Brush,
    pub border: Brush,
    pub text_strong: Brush,
    pub accent: Brush,
    pub accent_success: Brush,
    pub accent_danger: Brush,
    pub recording: Brush,
}

impl Default for ThemeTokens {
    fn default() -> Self {
        let c = |hex: &str| parse_color(hex).expect("valid default color");
        Self {
            dark_mode: true,
            radius: 12.0,
            background: c("#141218"),
            text_main: c("#E6E0E9"),
            card_bg: c("#211F26"),
            card_border: c("#49454F"),
            surface: Brush::SolidColor(c("#211F26")),
            surface_alt: Brush::SolidColor(c("#2B2930")),
            border: Brush::SolidColor(c("#49454F")),
            text_strong: Brush::SolidColor(c("#E6E0E9")),
            accent: Brush::SolidColor(c("#D0BCFF")),
            accent_success: Brush::SolidColor(c("#4CAF50")),
            accent_danger: Brush::SolidColor(c("#F2B8B5")),
            recording: Brush::SolidColor(c("#F2B8B5")),
        }
    }
}

impl ThemeTokens {
    pub fn from_voice_theme(t: &VoiceTheme) -> Self {
        let d = Self::default();
        let color = |hex: &str, fallback: Color| parse_color(hex).unwrap_or(fallback);
        let brush = |hex: &str, fallback: &Brush| {
            parse_color(hex)
                .map(Brush::SolidColor)
                .unwrap_or_else(|| fallback.clone())
        };
        Self {
            dark_mode: t.dark_mode,
            radius: t.radius,
            background: color(&t.background, d.background),
            text_main: color(&t.text_main, d.text_main),
            card_bg: color(&t.card_bg, d.card_bg),
            card_border: color(&t.card_border, d.card_border),
            surface: brush(&t.surface, &d.surface),
            surface_alt: brush(&t.surface_alt, &d.surface_alt),
            border: brush(&t.border, &d.border),
            text_strong: brush(&t.text_strong, &d.text_strong),
            accent: brush(&t.accent, &d.accent),
            accent_success: brush(&t.accent_success, &d.accent_success),
            accent_danger: brush(&t.accent_danger, &d.accent_danger),
            recording: brush(&t.recording, &d.recording),
        }
    }

    /// Color of a solid brush (configuration tokens accept brushes for legacy reasons).
    fn solid(brush: &Brush) -> Color {
        match brush {
            Brush::SolidColor(color) => *color,
            _ => Color::from_rgb_u8(0, 0, 0),
        }
    }

    pub fn apply_typed(&self, g: &crate::Theme) {
        g.set_dark_mode(self.dark_mode);
        g.set_m3_shape_md(self.radius);
        g.set_m3_surface(self.background);
        g.set_m3_background(self.background);
        g.set_m3_on_surface(self.text_main);
        g.set_m3_on_background(self.text_main);
        g.set_m3_on_primary(Self::solid(&self.text_strong));
        g.set_m3_surface_container(self.card_bg);
        g.set_m3_outline_variant(self.card_border);
        g.set_m3_surface_container_high(Self::solid(&self.surface_alt));
        g.set_m3_primary(Self::solid(&self.accent));
        g.set_m3_success(Self::solid(&self.accent_success));
        g.set_m3_error(Self::solid(&self.accent_danger));
    }
}

pub fn apply_voice_theme_typed(g: &crate::Theme, t: &VoiceTheme) {
    ThemeTokens::from_voice_theme(t).apply_typed(g);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rgb_and_rgba() {
        let rgb = parse_color("#1E1E1E").expect("rgb");
        assert_eq!(
            (rgb.red(), rgb.green(), rgb.blue(), rgb.alpha()),
            (30, 30, 30, 255)
        );
        let rgba = parse_color("1E1E1EB8").expect("rgba");
        assert_eq!(
            (rgba.red(), rgba.green(), rgba.blue(), rgba.alpha()),
            (30, 30, 30, 184)
        );
        assert!(parse_color("#12345").is_none());
        assert!(parse_color("not-a-color").is_none());
    }

    #[test]
    fn default_voice_theme_matches_default_tokens() {
        let from_voice = ThemeTokens::from_voice_theme(&VoiceTheme::default());
        assert_eq!(from_voice, ThemeTokens::default());
    }

    /// UI colors must come from tokens in `ui/theme.slint`; no literal `#rrggbb`
    /// is allowed in any other `.slint` file.
    #[test]
    fn no_hardcoded_hex_outside_theme_tokens() {
        fn visit(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).expect("read ui dir") {
                let path = entry.expect("dir entry").path();
                if path.is_dir() {
                    visit(&path, out);
                } else if path.extension().is_some_and(|e| e == "slint") {
                    out.push(path);
                }
            }
        }

        fn has_hex(text: &str) -> bool {
            let bytes = text.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b'#' {
                    let mut n = 0;
                    while i + 1 + n < bytes.len() && bytes[i + 1 + n].is_ascii_hexdigit() {
                        n += 1;
                    }
                    let boundary =
                        i + 1 + n >= bytes.len() || !bytes[i + 1 + n].is_ascii_alphanumeric();
                    if boundary && (n == 6 || n == 8) {
                        return true;
                    }
                }
                i += 1;
            }
            false
        }

        let ui_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        let mut files = Vec::new();
        visit(&ui_dir, &mut files);
        let mut offenders = Vec::new();
        for path in files {
            let rel = path.strip_prefix(&ui_dir).expect("strip ui dir");
            if rel == std::path::Path::new("theme.slint") {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("read slint file");
            if has_hex(&text) {
                offenders.push(rel.display().to_string());
            }
        }
        assert!(
            offenders.is_empty(),
            "hardcoded hex colors found outside theme.slint: {offenders:?}"
        );
    }

    #[test]
    fn invalid_colors_fall_back_to_defaults() {
        let t = VoiceTheme {
            accent: "garbage".into(),
            radius: 12.0,
            ..Default::default()
        };
        let tokens = ThemeTokens::from_voice_theme(&t);
        assert_eq!(tokens.accent, ThemeTokens::default().accent);
        assert_eq!(tokens.radius, 12.0);
    }
}