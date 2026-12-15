//! Colours, palettes, themes. Pure data, shared by the file and window back ends.

pub type Rgb = [u8; 3];

pub fn default_palette() -> Vec<Rgb> {
    // Tableau 10
    vec![
        [78, 121, 167], [242, 142, 43], [225, 87, 89], [118, 183, 178], [89, 161, 79],
        [237, 201, 72], [176, 122, 161], [255, 157, 167], [156, 117, 95], [186, 176, 172],
    ]
}

pub fn named_palette(name: &str) -> Option<Vec<Rgb>> {
    Some(match name.to_ascii_lowercase().as_str() {
        "default" | "tab10" | "tableau" => default_palette(),
        "bright" => vec![[230, 25, 75], [60, 180, 75], [0, 130, 200], [245, 130, 48], [145, 30, 180], [70, 240, 240]],
        "pastel" => vec![[174, 199, 232], [255, 187, 120], [152, 223, 138], [255, 152, 150], [197, 176, 213]],
        "mono" | "gray" | "grey" => vec![[40, 40, 40], [110, 110, 110], [170, 170, 170], [215, 215, 215]],
        _ => return None,
    })
}

pub fn parse_color(s: &str) -> Option<Rgb> {
    if let Some(h) = s.strip_prefix('#') {
        let p = |i: usize, n: usize| u8::from_str_radix(&h[i..i + n], 16).ok();
        return match h.len() {
            6 => Some([p(0, 2)?, p(2, 2)?, p(4, 2)?]),
            3 => Some([p(0, 1)? * 17, p(1, 1)? * 17, p(2, 1)? * 17]),
            _ => None,
        };
    }
    Some(match s.to_ascii_lowercase().as_str() {
        "black" => [0, 0, 0], "white" => [255, 255, 255], "red" => [214, 39, 40],
        "green" => [44, 160, 44], "blue" => [31, 119, 180], "orange" => [255, 127, 14],
        "purple" => [148, 103, 189], "brown" => [140, 86, 75], "pink" => [227, 119, 194],
        "gray" | "grey" => [127, 127, 127], "yellow" => [220, 190, 30], "cyan" => [23, 190, 207],
        _ => return None,
    })
}

/// `(background, foreground, grid)`
pub fn theme(dark: bool) -> (Rgb, Rgb, Rgb) {
    if dark { ([24, 26, 31], [220, 222, 228], [70, 74, 84]) } else { ([255, 255, 255], [30, 30, 30], [210, 210, 214]) }
}

pub const GAIN: Rgb = [38, 166, 91];
pub const LOSS: Rgb = [226, 69, 69];



