//! Look and feel: Inter and JetBrains Mono (bundled, so every desktop gets
//! the same type), Phosphor icons, one rust accent (the app is named after an
//! iron oxide), light, dark and OLED (dark on pure black).

use crate::store::{Design, Env, FontFace, FontPick, Settings, ThemePref};
use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle, Theme, ThemePreference, Visuals};
use std::process::Command;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};

#[derive(Clone, Copy)]
pub struct Pal {
    pub accent: Color32,
    pub on_accent: Color32,
    pub muted: Color32,
    pub keyword: Color32,
    pub string: Color32,
    pub comment: Color32,
    pub number: Color32,
    pub bind: Color32,
    pub function: Color32,
    pub ok: Color32,
    pub warn: Color32,
    pub err: Color32,
    pub added: Color32,
    pub changed: Color32,
    pub deleted: Color32,
    pub cell_sel: Color32,
    /// Behind the statement that is running.
    pub running: Color32,
}

static GRAPHITE: AtomicBool = AtomicBool::new(false);

/// The Graphite design is on (Settings, Design); otherwise the original one.
pub fn graphite() -> bool {
    GRAPHITE.load(Ordering::Relaxed)
}

static OLED: AtomicBool = AtomicBool::new(false);

/// The dark colours lie on pure black (Settings, Theme).
fn oled() -> bool {
    OLED.load(Ordering::Relaxed)
}

/// Light blue on paper, deep blue in the dark: code keeps 4.5:1 on it.
fn running_tint(dark: bool) -> Color32 {
    if dark { Color32::from_rgba_unmultiplied(0x2F, 0x7B, 0xFF, 52) } else { Color32::from_rgba_unmultiplied(0x4F, 0xA3, 0xFF, 48) }
}

const fn rgb(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

/// Graphite's surfaces: sheets (editor, results) lie one tone above the ground.
#[derive(Clone, Copy)]
pub struct Tone {
    pub ground: Color32,
    pub sheet: Color32,
    pub raised: Color32,
    pub line: Color32,
    /// Edge of keys, fields and buttons.
    pub edge: Color32,
    /// The line with the cursor.
    pub band: Color32,
    pub text: Color32,
    pub strong: Color32,
    pub faint: Color32,
    pub blue: Color32,
    /// Bars behind the numbers of a result.
    pub bar: Color32,
}

pub fn tone(dark: bool) -> Tone {
    if dark && oled() {
        Tone {
            ground: Color32::BLACK,
            sheet: rgb(0x0D0C0B),
            raised: rgb(0x211E1C),
            line: rgb(0x2A2623),
            edge: rgb(0x45403B),
            band: rgb(0x181614),
            text: rgb(0xCFC8C2),
            strong: rgb(0xF0ECE8),
            faint: rgb(0x8A817A),
            blue: rgb(0x86B4DE),
            bar: rgb(0x9A5A38),
        }
    } else if dark {
        Tone {
            ground: rgb(0x121110),
            sheet: rgb(0x1C1A18),
            raised: rgb(0x2A2724),
            line: rgb(0x2F2B28),
            edge: rgb(0x45403B),
            band: rgb(0x24211F),
            text: rgb(0xCFC8C2),
            strong: rgb(0xF0ECE8),
            faint: rgb(0x8A817A),
            blue: rgb(0x86B4DE),
            bar: rgb(0x9A5A38),
        }
    } else {
        Tone {
            ground: rgb(0xE9E5E1),
            sheet: rgb(0xFBFAF8),
            raised: rgb(0xEEEAE6),
            line: rgb(0xDDD7D1),
            edge: rgb(0xC3BAB2),
            band: rgb(0xF3EFEB),
            text: rgb(0x3A342F),
            strong: rgb(0x1C1714),
            faint: rgb(0x736A62),
            blue: rgb(0x2B5F95),
            bar: rgb(0xDBA283),
        }
    }
}

/// Copper marks where you are and nothing else; amber is production or
/// uncommitted, red is failed.
fn graphite_pal(dark: bool) -> Pal {
    let tint = |c: Color32, a: u8| Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a);
    let (accent, ok, warn, err) = if dark {
        (rgb(0xE67E45), rgb(0x7FC592), rgb(0xF0C24B), rgb(0xFF6B66))
    } else {
        (rgb(0xB5481A), rgb(0x2F6B3A), rgb(0x85560A), rgb(0xB4232A))
    };
    let [on_accent, muted, keyword, string, comment, number, bind, function] = if dark {
        [0x1F0F06, 0xA79E97, 0xDC9A70, 0xA9C48F, 0x9E958E, 0x93BEDF, 0xE39AB8, 0xE9CF9A]
    } else {
        [0xFFFFFF, 0x625A53, 0x9A4318, 0x4B6626, 0x6C635B, 0x2B5F95, 0x9C3364, 0x735208]
    }
    .map(rgb);
    Pal {
        accent,
        on_accent,
        muted,
        keyword,
        string,
        comment,
        number,
        bind,
        function,
        ok,
        warn,
        err,
        added: tint(ok, 34),
        changed: tint(warn, 34),
        deleted: tint(err, 34),
        cell_sel: tint(accent, if dark { 40 } else { 34 }),
        running: running_tint(dark),
    }
}

pub fn env_color(env: Env, dark: bool) -> Color32 {
    match env {
        Env::Prod => graphite_pal(dark).warn,
        Env::Test => graphite_pal(dark).bind,
        Env::Dev => graphite_pal(dark).ok,
        Env::Lab => tone(dark).blue,
    }
}

/// An environment tag with its left edge and centre line at `at`: production
/// is solid, the others are only tinted.
pub fn env_tag(p: &egui::Painter, at: egui::Pos2, env: Env, dark: bool) -> egui::Rect {
    let c = env_color(env, dark);
    let solid = env == Env::Prod;
    // the same signal yellow on light and dark
    let (fill, ink) = if solid { (rgb(0xF0C24B), rgb(0x1F0F06)) } else { (c.gamma_multiply(0.18), c) };
    let g = p.layout_no_wrap(env.label().into(), semibold(10.0), ink);
    let r = egui::Rect::from_min_size(at - egui::vec2(0.0, 8.0), egui::vec2(g.size().x + 10.0, 16.0));
    p.rect_filled(r, 4.0, fill);
    p.galley(r.center() - g.size() / 2.0, g, ink);
    r
}

/// A sheet of the Graphite design, under whatever is drawn next.
pub fn sheet(ui: &egui::Ui, r: egui::Rect) {
    ui.painter().rect_filled(r, 10.0, ui.visuals().window_fill);
}

pub fn pal(dark: bool) -> Pal {
    if graphite() {
        return graphite_pal(dark);
    }
    if dark {
        Pal {
            accent: Color32::from_rgb(0xE0, 0x7A, 0x45),
            on_accent: Color32::from_rgb(0x1B, 0x0F, 0x08),
            muted: Color32::from_rgb(0x9A, 0xA1, 0xAB),
            keyword: Color32::from_rgb(0x7F, 0xAE, 0xF5),
            string: Color32::from_rgb(0xE6, 0xA8, 0x6E),
            comment: Color32::from_rgb(0x8B, 0x93, 0x9E),
            number: Color32::from_rgb(0x55, 0xC6, 0xB5),
            bind: Color32::from_rgb(0xF2, 0x8B, 0x8B),
            function: Color32::from_rgb(0x6C, 0xCB, 0xDF),
            ok: Color32::from_rgb(0x7D, 0xC9, 0x6E),
            warn: Color32::from_rgb(0xE8, 0xB8, 0x4A),
            err: Color32::from_rgb(0xF2, 0x7B, 0x7B),
            added: Color32::from_rgba_unmultiplied(0x7D, 0xC9, 0x6E, 34),
            changed: Color32::from_rgba_unmultiplied(0xE8, 0xB8, 0x4A, 34),
            deleted: Color32::from_rgba_unmultiplied(0xF2, 0x7B, 0x7B, 34),
            cell_sel: Color32::from_rgba_unmultiplied(0xE0, 0x7A, 0x45, 56),
            running: running_tint(dark),
        }
    } else {
        Pal {
            accent: Color32::from_rgb(0xB7, 0x41, 0x0E),
            on_accent: Color32::WHITE,
            muted: Color32::from_rgb(0x52, 0x5C, 0x6B),
            keyword: Color32::from_rgb(0x1E, 0x40, 0xAF),
            string: Color32::from_rgb(0x9A, 0x34, 0x12),
            comment: Color32::from_rgb(0x5B, 0x6B, 0x82),
            number: Color32::from_rgb(0x0F, 0x76, 0x6E),
            bind: Color32::from_rgb(0xB9, 0x1C, 0x1C),
            function: Color32::from_rgb(0x0E, 0x74, 0x90),
            ok: Color32::from_rgb(0x2F, 0x6B, 0x12),
            warn: Color32::from_rgb(0x92, 0x5A, 0x06),
            err: Color32::from_rgb(0xB4, 0x23, 0x18),
            added: Color32::from_rgba_unmultiplied(0x4D, 0x7C, 0x0F, 30),
            changed: Color32::from_rgba_unmultiplied(0xD9, 0x9A, 0x06, 40),
            deleted: Color32::from_rgba_unmultiplied(0xB4, 0x23, 0x18, 30),
            cell_sel: Color32::from_rgba_unmultiplied(0xB7, 0x41, 0x0E, 58),
            running: running_tint(dark),
        }
    }
}

pub fn of(ui: &egui::Ui) -> Pal {
    pal(ui.visuals().dark_mode)
}

fn gsetting(key: &str) -> Option<String> {
    gsetting_of("org.gnome.desktop.interface", key)
}

pub fn gsetting_of(schema: &str, key: &str) -> Option<String> {
    // without GNOME's schemas gsettings fails with empty output (KDE, Xfce, containers)
    let out = Command::new("gsettings").args(["get", schema, key]).output().ok().filter(|o| o.status.success())?;
    let s = String::from_utf8(out.stdout).ok()?;
    Some(s.trim().trim_matches('\'').to_string())
}

/// macOS system fonts: SF Pro and SF Mono, with older fallbacks.
#[cfg(target_os = "macos")]
fn font_file(setting: &str, _fallback: &str) -> Option<Vec<u8>> {
    let files: &[&str] = if setting == "font-name" {
        &["/System/Library/Fonts/SFNS.ttf", "/System/Library/Fonts/Helvetica.ttc"]
    } else {
        &["/System/Library/Fonts/SFNSMono.ttf", "/System/Library/Fonts/Menlo.ttc"]
    };
    files.iter().find_map(|f| std::fs::read(f).ok())
}

/// Windows system fonts: Segoe UI, and Cascadia Mono (Windows 11) or Consolas.
#[cfg(windows)]
fn font_file(setting: &str, _fallback: &str) -> Option<Vec<u8>> {
    let dir = std::path::PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into())).join("Fonts");
    let files: &[&str] = if setting == "font-name" { &["segoeui.ttf"] } else { &["CascadiaMono.ttf", "consola.ttf"] };
    files.iter().find_map(|f| std::fs::read(dir.join(f)).ok())
}

/// Resolve a GNOME font setting like "Adwaita Sans 11" to a font file.
#[cfg(all(unix, not(target_os = "macos")))]
fn font_file(setting: &str, fallback: &str) -> Option<Vec<u8>> {
    let spec = gsetting(setting).unwrap_or_else(|| fallback.into());
    let family = spec.rsplit_once(' ').filter(|(_, size)| size.parse::<f32>().is_ok()).map_or(spec.as_str(), |(f, _)| f);
    let out = Command::new("fc-match").args(["-f", "%{file}", family]).output().ok()?;
    let path = String::from_utf8(out.stdout).ok()?;
    std::fs::read(path.trim()).ok()
}

/// Phosphor maps a-z, space and '-' to blank ligature glyphs. Move those
/// cmap segments into the surrogate range, which no `char` can hit, so the
/// icon font can go first, ahead of UI fonts with private-use glyphs of their own.
fn icon_font(design: Design) -> Vec<u8> {
    // Bold: at 13-14 px Regular's strokes are thinner than the text's and look faint.
    // Graphite wants the lighter line; both use the same codepoints.
    let variant = if design == Design::Graphite { egui_phosphor::Variant::Regular } else { egui_phosphor::Variant::Bold };
    let mut d = variant.font_bytes().to_vec();
    let be16 = |d: &[u8], o: usize| u16::from_be_bytes([d[o], d[o + 1]]) as usize;
    let be32 = |d: &[u8], o: usize| u32::from_be_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]]) as usize;
    for i in 0..be16(&d, 4) {
        let rec = 12 + 16 * i;
        if &d[rec..rec + 4] == b"hhea" {
            // rows of 1.2 em instead of 1, or the lines of a paragraph touch
            let (asc, desc) = (be32(&d, rec + 8) + 4, be32(&d, rec + 8) + 6);
            let (a, b) = (be16(&d, asc) as i16, be16(&d, desc) as i16);
            let lead = (a - b) / 10;
            d[asc..asc + 2].copy_from_slice(&(a + lead).to_be_bytes());
            d[desc..desc + 2].copy_from_slice(&(b - lead).to_be_bytes());
        }
        if &d[rec..rec + 4] != b"cmap" {
            continue;
        }
        let cmap = be32(&d, rec + 8);
        for t in 0..be16(&d, cmap + 2) {
            let sub = cmap + be32(&d, cmap + 4 + 8 * t + 4);
            if be16(&d, sub) != 4 {
                continue;
            }
            let segx2 = be16(&d, sub + 6);
            let (ends, starts) = (sub + 14, sub + 14 + segx2 + 2);
            for s in 0..segx2 / 2 {
                if be16(&d, ends + 2 * s) >= 0xE000 {
                    break;
                }
                let v = (0xD800 + s as u16).to_be_bytes();
                d[ends + 2 * s..ends + 2 * s + 2].copy_from_slice(&v);
                d[starts + 2 * s..starts + 2 * s + 2].copy_from_slice(&v);
            }
        }
    }
    d
}

/// The name of the icon font.
const ICONS: &str = "phosphor";
/// The family of [`semibold`] text.
const SEMIBOLD: &str = "semibold";

/// The icon font goes first, so it sets every row, with the baseline 0.4375 em below the
/// middle. Icons are centred in that; capitals (0.727 em in Inter, 0.73 in JetBrains Mono)
/// need this lift.
const TEXT_LIFT: f32 = 0.727 / 2.0 - 0.4375;

fn add_font(fonts: &mut FontDefinitions, name: &str, mut data: FontData, families: &[FontFamily]) {
    if name != ICONS {
        data.tweak.y_offset_factor = TEXT_LIFT;
    }
    fonts.font_data.insert(name.into(), Arc::new(data));
    for fam in families {
        fonts.families.entry(fam.clone()).or_default().insert(0, name.into());
    }
}

/// Folders that hold installed fonts.
// shortcut: fixed folders, not fontconfig's list; ask `fc-list` if fonts elsewhere go missing on Linux
fn font_dirs() -> Vec<PathBuf> {
    let home = crate::store::home();
    if cfg!(target_os = "macos") {
        vec!["/System/Library/Fonts".into(), "/Library/Fonts".into(), home.join("Library/Fonts")]
    } else if cfg!(windows) {
        let mut v = vec![PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into())).join("Fonts")];
        v.extend(std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Microsoft\\Windows\\Fonts")));
        v
    } else {
        let data = std::env::var_os("XDG_DATA_HOME").map_or_else(|| home.join(".local/share"), PathBuf::from);
        vec!["/usr/share/fonts".into(), "/usr/local/share/fonts".into(), data.join("fonts"), home.join(".fonts")]
    }
}

/// Every font family under `dirs`, sorted by name. Reads each file, so it is slow.
fn scan_fonts(dirs: &[PathBuf]) -> Vec<FontPick> {
    use skrifa::{MetadataProvider, attribute::Style, instance::{LocationRef, Size}, raw::FileRef, string::StringId};
    // family -> (face, weight, upright, mono) of every face found
    let mut faces: BTreeMap<String, Vec<(FontFace, f32, bool, bool)>> = BTreeMap::new();
    let mut stack: Vec<PathBuf> = dirs.to_vec();
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for path in entries.flatten().map(|e| e.path()) {
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            if !matches!(ext.as_str(), "ttf" | "otf" | "ttc" | "otc") {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else { continue };
            let Ok(file) = FileRef::new(&bytes) else { continue };
            for (index, font) in file.fonts().enumerate() {
                let Ok(font) = font else { continue };
                let name = |id| font.localized_strings(id).english_or_first().map(|s| s.chars().collect::<String>());
                let Some(family) = name(StringId::TYPOGRAPHIC_FAMILY_NAME).or_else(|| name(StringId::FAMILY_NAME)) else { continue };
                // macOS hides its private system faces behind a leading dot
                if family.is_empty() || family.starts_with('.') {
                    continue;
                }
                let a = font.attributes();
                let mono = font.metrics(Size::unscaled(), LocationRef::default()).is_monospace;
                let face = FontFace { file: path.clone(), index: index as u32 };
                faces.entry(family).or_default().push((face, a.weight.value(), a.style == Style::Normal, mono));
            }
        }
    }
    let closest = |list: &[(FontFace, f32, bool, bool)], want: f32, range: std::ops::RangeInclusive<f32>| {
        list.iter().filter(|f| f.2 && range.contains(&f.1)).min_by(|a, b| (a.1 - want).abs().total_cmp(&(b.1 - want).abs())).map(|f| f.0.clone())
    };
    faces
        .into_iter()
        .filter_map(|(family, list)| {
            let regular = closest(&list, 400.0, 1.0..=1000.0)?;
            let mono = list.iter().any(|f| f.0 == regular && f.3);
            Some(FontPick { semibold: closest(&list, 600.0, 550.0..=700.0), family, regular, mono })
        })
        .collect()
}

static FONT_LIST: OnceLock<Vec<FontPick>> = OnceLock::new();
static FONT_SCAN: Once = Once::new();

/// Installed font families; the first call starts a scan on a background
/// thread and gives None until it is done.
pub fn installed_fonts(ctx: &egui::Context) -> Option<&'static [FontPick]> {
    FONT_SCAN.call_once(|| {
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = FONT_LIST.set(scan_fonts(&font_dirs()));
            ctx.request_repaint();
        });
    });
    FONT_LIST.get().map(Vec::as_slice)
}

/// Settings dropdown for a font family; None stands for the bundled font.
pub fn font_picker(ui: &mut egui::Ui, id: &str, pick: &mut Option<FontPick>, builtin: &str, mono_only: bool) {
    let list = installed_fonts(ui.ctx());
    let shown = pick.as_ref().map_or(builtin, |f| f.family.as_str());
    egui::ComboBox::from_id_salt(id).selected_text(shown).width(220.0).height(320.0).show_ui(ui, |ui| {
        if ui.selectable_label(pick.is_none(), builtin).clicked() {
            *pick = None;
        }
        let Some(list) = list else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Looking for installed fonts…");
            });
            return;
        };
        for f in list.iter().filter(|f| !mono_only || f.mono) {
            if ui.selectable_label(pick.as_ref().is_some_and(|p| p.family == f.family), &f.family).clicked() {
                *pick = Some(f.clone());
            }
        }
    });
}

/// A face of an installed font, at `weight` if it is a variable font.
fn face_data(face: &FontFace, weight: f32) -> Option<FontData> {
    let bytes = std::fs::read(&face.file).ok()?;
    let coords = egui::epaint::text::VariationCoords::new([(b"wght", weight)]);
    Some(FontData::from_blob(Arc::new(bytes), face.index).tweak(egui::FontTweak { coords, ..Default::default() }))
}

pub fn install_fonts(ctx: &egui::Context, s: &Settings) {
    let mut fonts = FontDefinitions::default();
    let semibold = FontFamily::Name(SEMIBOLD.into());
    // the desktop's fonts stay as fallbacks for scripts Inter and JetBrains Mono lack
    for (name, setting, fallback, family) in [
        ("ui", "font-name", "sans-serif", FontFamily::Proportional),
        ("mono", "monospace-font-name", "monospace", FontFamily::Monospace),
    ] {
        if let Some(bytes) = font_file(setting, fallback) {
            add_font(&mut fonts, name, FontData::from_owned(bytes), &[family]);
        }
    }
    add_font(&mut fonts, "inter", FontData::from_static(include_bytes!("../assets/fonts/Inter-Regular.ttf")), &[FontFamily::Proportional]);
    add_font(&mut fonts, "jetbrains-mono", FontData::from_static(include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf")), &[FontFamily::Monospace]);
    // a picked font goes ahead of the bundled one, which stays as a fallback (or if the file is gone)
    if let Some(data) = s.ui_font.as_ref().and_then(|f| face_data(&f.regular, 400.0)) {
        add_font(&mut fonts, "picked-ui", data, &[FontFamily::Proportional]);
    }
    if let Some(data) = s.mono_font.as_ref().and_then(|f| face_data(&f.regular, 400.0)) {
        add_font(&mut fonts, "picked-mono", data, &[FontFamily::Monospace]);
    }
    let rest = fonts.families[&FontFamily::Proportional].clone();
    fonts.families.insert(semibold.clone(), rest);
    add_font(&mut fonts, "inter-semibold", FontData::from_static(include_bytes!("../assets/fonts/Inter-SemiBold.ttf")), std::slice::from_ref(&semibold));
    if let Some(data) = s.ui_font.as_ref().and_then(|f| face_data(f.semibold.as_ref().unwrap_or(&f.regular), 600.0)) {
        add_font(&mut fonts, "picked-ui-semibold", data, std::slice::from_ref(&semibold));
    }
    let icons = FontData::from_owned(icon_font(s.design));
    add_font(&mut fonts, ICONS, icons, &[FontFamily::Proportional, FontFamily::Monospace, semibold]);
    ctx.set_fonts(fonts);
}

/// Inter SemiBold, for titles and headings.
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

/// The system's reduce-motion switch; motion is off when it is on.
pub fn animations_enabled() -> bool {
    if cfg!(target_os = "macos") {
        let out = Command::new("defaults").args(["read", "com.apple.universalaccess", "reduceMotion"]).output();
        return !out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "1");
    }
    #[cfg(windows)]
    {
        // Settings > Accessibility > Visual effects > Animation effects
        use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW};
        let mut on: i32 = 1;
        // SAFETY: the call writes one BOOL into `on`
        unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut on).cast(), 0) };
        return on != 0;
    }
    #[allow(unreachable_code)]
    gsetting("enable-animations").is_none_or(|v| v != "false")
}

fn visuals(dark: bool) -> Visuals {
    let p = pal(dark);
    let mut v = if dark { Visuals::dark() } else { Visuals::light() };
    let (panel, window, extreme, faint, line, text) = if graphite() {
        let t = tone(dark);
        (t.ground, t.sheet, if dark && oled() { Color32::BLACK } else if dark { rgb(0x151312) } else { Color32::WHITE }, t.band, t.line, t.text)
    } else if dark && oled() {
        (Color32::BLACK, rgb(0x0C0D0F), Color32::BLACK, rgb(0x121417), rgb(0x2A2E34), rgb(0xE6E8EB))
    } else if dark {
        (
            Color32::from_rgb(0x1A, 0x1C, 0x20),
            Color32::from_rgb(0x22, 0x25, 0x2A),
            Color32::from_rgb(0x13, 0x15, 0x18),
            Color32::from_rgb(0x20, 0x23, 0x28),
            Color32::from_rgb(0x30, 0x34, 0x3B),
            Color32::from_rgb(0xE6, 0xE8, 0xEB),
        )
    } else {
        (
            Color32::from_rgb(0xF4, 0xF5, 0xF7),
            Color32::from_rgb(0xFF, 0xFF, 0xFF),
            Color32::from_rgb(0xFF, 0xFF, 0xFF),
            Color32::from_rgb(0xF0, 0xF2, 0xF5),
            Color32::from_rgb(0xDD, 0xE1, 0xE7),
            Color32::from_rgb(0x0F, 0x17, 0x2A),
        )
    };
    v.panel_fill = panel;
    v.window_fill = window;
    v.extreme_bg_color = extreme;
    v.text_edit_bg_color = Some(extreme);
    v.faint_bg_color = faint;
    v.window_stroke = Stroke::new(1.0, line);
    v.hyperlink_color = p.accent;
    v.warn_fg_color = p.warn;
    v.error_fg_color = p.err;
    v.selection.bg_fill = p.cell_sel.gamma_multiply(1.6);
    v.selection.stroke = Stroke::new(1.0, p.accent);
    v.text_cursor.stroke = Stroke::new(2.0, p.accent);
    v.window_corner_radius = CornerRadius::same(12);
    v.menu_corner_radius = CornerRadius::same(8);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, line);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, text);
    for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
        w.corner_radius = CornerRadius::same(6);
        w.expansion = 0.0;
    }
    v.widgets.inactive.fg_stroke = Stroke::new(1.0, text);
    // fields and buttons keep a visible edge (about 2:1), also on white dialogs
    let edge = if dark { Color32::from_rgb(0x4A, 0x4F, 0x57) } else { Color32::from_rgb(0xBF, 0xC5, 0xCD) };
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, edge);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0, text);
    v.widgets.active.bg_stroke = Stroke::new(1.0, p.accent);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, if dark { Color32::from_rgb(0x6B, 0x71, 0x7B) } else { Color32::from_rgb(0x8D, 0x94, 0x9E) });
    if graphite() {
        let t = tone(dark);
        v.widgets.inactive.bg_stroke = Stroke::new(1.0, t.edge);
        v.widgets.hovered.bg_stroke = Stroke::new(1.0, t.faint);
        // `strong` text takes the active colour
        v.widgets.active.fg_stroke = Stroke::new(1.0, t.strong);
        for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
            (w.weak_bg_fill, w.bg_fill) = (t.raised, t.raised);
        }
    }
    v
}

/// Buttons and check boxes keep their idle look under the pointer; [`hover_veil`]
/// fades the hover in and out instead of egui's switch from one frame to the next.
struct CalmHover;

impl CalmHover {
    fn args<'a>(a: &egui::widget_style::StyleArgs<'a>) -> egui::widget_style::StyleArgs<'a> {
        use egui::widget_style::{StyleArgs, WidgetState};
        let state = if a.state == WidgetState::Hovered { WidgetState::Inactive } else { a.state };
        StyleArgs { classes: a.classes, state, stack: a.stack, style: a.style, ctx: a.ctx }
    }
}

impl egui::theme::StyleProvider<egui::widget_style::ButtonStyle> for CalmHover {
    fn style(&mut self, a: &egui::widget_style::StyleArgs<'_>) -> egui::widget_style::ButtonStyle {
        egui::theme::DefaultStyle.style(&Self::args(a))
    }
}

impl egui::theme::StyleProvider<egui::widget_style::CheckboxStyle> for CalmHover {
    fn style(&mut self, a: &egui::widget_style::StyleArgs<'_>) -> egui::widget_style::CheckboxStyle {
        egui::theme::DefaultStyle.style(&Self::args(a))
    }
}

/// 0 to 1 for a hover that fades in and out. egui starts an id it has not seen
/// at its target, so a first hover would pop in: start it at 0 instead.
pub fn hover_fade(ctx: &egui::Context, id: egui::Id, hovered: bool) -> f32 {
    let time = ctx.global_style().animation_time;
    let seen = id.with("hover_seen");
    if hovered && ctx.data(|d| d.get_temp::<bool>(seen)).is_none() {
        ctx.data_mut(|d| d.insert_temp(seen, true));
        ctx.animate_bool_with_time(id, false, time);
    }
    ctx.animate_bool_with_time(id, hovered, time)
}

/// Widgets that draw their own hover, so [`hover_veil`] leaves them alone this frame.
pub fn own_hover(ctx: &egui::Context, id: egui::Id) {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Vec<egui::Id>>(egui::Id::unique("own_hover")).push(id));
}

/// After the frame: a light veil over the clickable widget under the pointer
/// (and the one it just left), faded in and out.
pub fn hover_veil(ctx: &egui::Context) {
    let (key, own) = (egui::Id::unique("hover_veil"), egui::Id::unique("own_hover"));
    let skip: Vec<egui::Id> = ctx.data_mut(|d| d.remove_temp(own)).unwrap_or_default();
    let hovered: Vec<egui::Response> = ctx
        .viewport(|v| v.interact_widgets.hovered.iter().copied().collect::<Vec<_>>())
        .into_iter()
        .filter_map(|id| ctx.read_response(id))
        // only plain click targets: text fields, sliders and drag handles have their own feedback
        .filter(|r| r.sense == egui::Sense::click() && r.enabled() && !skip.contains(&r.id))
        .collect();
    let mut fading: Vec<(egui::Id, egui::Rect, egui::LayerId)> = ctx.data(|d| d.get_temp(key)).unwrap_or_default();
    for r in &hovered {
        match fading.iter_mut().find(|f| f.0 == r.id) {
            Some(f) => *f = (r.id, r.interact_rect, r.layer_id),
            None => fading.push((r.id, r.interact_rect, r.layer_id)),
        }
    }
    let veil = if ctx.global_style().visuals.dark_mode { Color32::from_white_alpha(20) } else { Color32::from_black_alpha(16) };
    fading.retain(|&(id, rect, layer)| {
        let t = hover_fade(ctx, id.with(key), hovered.iter().any(|r| r.id == id));
        if t > 0.0 {
            ctx.layer_painter(layer).rect_filled(rect, 6.0, veil.gamma_multiply(t));
        }
        t > 0.0
    });
    ctx.data_mut(|d| d.insert_temp(key, fading));
}

pub fn apply(ctx: &egui::Context, s: &Settings) {
    GRAPHITE.store(s.design == Design::Graphite, Ordering::Relaxed);
    OLED.store(s.theme == ThemePref::Oled, Ordering::Relaxed);
    ctx.replace_widget_theme::<egui::widget_style::ButtonStyle>(CalmHover);
    ctx.replace_widget_theme::<egui::widget_style::CheckboxStyle>(CalmHover);
    for theme in [Theme::Light, Theme::Dark] {
        ctx.set_visuals_of(theme, visuals(theme == Theme::Dark));
        ctx.style_mut_of(theme, |st| {
            st.text_styles = [
                (TextStyle::Small, FontId::proportional(11.0)),
                (TextStyle::Body, FontId::proportional(13.0)),
                (TextStyle::Button, FontId::proportional(13.0)),
                (TextStyle::Monospace, FontId::monospace(13.0)),
                (TextStyle::Heading, semibold(18.0)),
            ]
            .into();
            st.spacing.item_spacing = egui::vec2(8.0, 6.0);
            st.spacing.button_padding = egui::vec2(10.0, 4.0);
            st.spacing.interact_size.y = 24.0;
            st.spacing.icon_spacing = 6.0;
            st.spacing.menu_margin = egui::Margin::same(6);
            st.spacing.window_margin = egui::Margin::same(14);
            st.interaction.selectable_labels = false;
            st.animation_time = if animations_enabled() { 0.12 } else { 0.0 };
            st.url_in_tooltip = false;
        });
    }
    ctx.set_theme(match s.theme {
        ThemePref::System => ThemePreference::System,
        ThemePref::Light => ThemePreference::Light,
        ThemePref::Dark | ThemePref::Oled => ThemePreference::Dark,
    });
}

pub fn mono(size: f32) -> egui::FontId {
    egui::FontId::monospace(size)
}

/// A spinner as high as the text beside it (egui's own is as high as a button).
pub fn spinner(ui: &mut egui::Ui) -> egui::Response {
    ui.add(egui::Spinner::new().size(16.0))
}

/// A filled call-to-action button in the accent colour.
pub fn primary(ui: &mut egui::Ui, text: impl Into<String>) -> egui::Response {
    let p = of(ui);
    let b = egui::Button::new(egui::RichText::new(text.into()).color(p.on_accent)).fill(p.accent);
    ui.add(if graphite() { b.stroke(Stroke::NONE) } else { b })
}

/// A tab of the Graphite result pane: plain text, underlined in copper while open.
pub fn text_tab(ui: &mut egui::Ui, on: bool, text: &str) -> egui::Response {
    let t = tone(ui.visuals().dark_mode);
    let p = of(ui);
    let (font, fg) = if on { (semibold(13.0), t.strong) } else { (FontId::proportional(13.0), p.muted) };
    let g = ui.painter().layout_no_wrap(text.to_owned(), font, fg);
    let (rect, r) = ui.allocate_exact_size(egui::vec2(g.size().x + 16.0, 34.0), egui::Sense::click());
    ui.painter().galley(rect.center() - g.size() / 2.0, g, fg);
    if on {
        let line = egui::Rect::from_min_max(rect.left_bottom() + egui::vec2(8.0, -2.0), rect.right_bottom() - egui::vec2(8.0, 0.0));
        ui.painter().rect_filled(line, 1.0, p.accent);
    }
    if r.has_focus() {
        ui.painter().rect_stroke(rect, 6.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
    }
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, on, text));
    r
}

/// Key names as this platform writes them: Cmd for Ctrl on macOS.
pub fn keys(k: &str) -> String {
    if cfg!(target_os = "macos") { k.replace("Ctrl", "Cmd") } else { k.to_string() }
}

/// A menu entry with its shortcut right-aligned and muted.
pub fn menu_item(ui: &mut egui::Ui, text: &str, shortcut: &str) -> egui::Response {
    ui.add(egui::Button::new(text).shortcut_text(keys(shortcut)))
}

/// A menu entry that toggles `on`: a tick in front while on, the shortcut on the right.
pub fn menu_toggle(ui: &mut egui::Ui, on: &mut bool, text: &str, shortcut: &str) -> egui::Response {
    let tick = egui::RichText::new(egui_phosphor::bold::CHECK).color(if *on { ui.visuals().text_color() } else { Color32::TRANSPARENT });
    let mut r = ui.add(egui::Button::new((tick, text)).shortcut_text(keys(shortcut)));
    if r.clicked() {
        *on = !*on;
        r.mark_changed();
    }
    r
}

/// A single-line field with its text centred vertically, level with the labels beside it
/// (egui puts it at the top, about 2 px above them).
pub fn line_edit(text: &mut dyn egui::TextBuffer) -> egui::TextEdit<'_> {
    egui::TextEdit::singleline(text).align(egui::Align2::LEFT_CENTER)
}

/// A checkbox whose box stays visible (3:1 edge) and fills with the accent when ticked.
pub fn check(ui: &mut egui::Ui, on: &mut bool, text: &str) -> egui::Response {
    let label = egui::RichText::new(text).color(ui.visuals().text_color());
    let ticked = *on;
    ui.scope(|ui| {
        toggle_look(ui, ticked);
        ui.checkbox(on, label)
    })
    .inner
}

/// A radio button styled like [`check`].
pub fn radio<T: PartialEq>(ui: &mut egui::Ui, current: &mut T, value: T, text: &str) -> egui::Response {
    let label = egui::RichText::new(text).color(ui.visuals().text_color());
    let picked = *current == value;
    ui.scope(|ui| {
        toggle_look(ui, picked);
        ui.radio_value(current, value, label)
    })
    .inner
}

/// The label keeps its own colour: egui paints label and tick with the same stroke.
fn toggle_look(ui: &mut egui::Ui, on: bool) {
    let p = of(ui);
    let edge = if graphite() {
        tone(ui.visuals().dark_mode).faint
    } else if ui.visuals().dark_mode {
        Color32::from_rgb(0x6B, 0x71, 0x7B)
    } else {
        Color32::from_rgb(0x8D, 0x94, 0x9E)
    };
    let w = &mut ui.visuals_mut().widgets;
    for (v, hovered) in [(&mut w.inactive, false), (&mut w.hovered, true), (&mut w.active, true)] {
        if on {
            v.bg_fill = p.accent;
            v.bg_stroke = Stroke::new(1.0, p.accent);
            v.fg_stroke = Stroke::new(2.0, p.on_accent);
        } else {
            v.bg_stroke = Stroke::new(1.0, if hovered { p.accent } else { edge });
        }
    }
}

/// Focus `r` when a dialog opens. egui leaves focus on the widget behind a
/// modal (the editor), so check the layer, not just "nothing focused".
pub fn autofocus(ui: &egui::Ui, r: &egui::Response) {
    let focus = ui.memory(|m| m.focused()).and_then(|id| ui.ctx().read_response(id));
    if !focus.is_some_and(|f| f.layer_id == r.layer_id) {
        r.request_focus();
    }
}

/// Enter pressed in a single-line field. egui drops focus only after the
/// frame, so `lost_focus` and the key press never show up together.
pub fn submitted(ui: &egui::Ui, r: &egui::Response) -> bool {
    (r.has_focus() || r.lost_focus()) && ui.input(|i| i.key_pressed(egui::Key::Enter))
}

/// Split the remaining space into top and bottom rects with a draggable
/// divider; `bottom_h` is the bottom height and follows the pointer 1:1.
pub fn vsplit(ui: &mut egui::Ui, id: egui::Id, bottom_h: &mut f32) -> (egui::Rect, egui::Rect) {
    let avail = ui.available_rect_before_wrap();
    // Graphite: the ground between two sheets, the toolbar inside the upper one
    let (gap, top_min) = if graphite() { (8.0, 170.0) } else { (7.0, 120.0) };
    let max = (avail.height() - top_min).max(90.0);
    *bottom_h = bottom_h.clamp(90.0, max);
    let split_y = avail.max.y - *bottom_h - gap;
    let top = egui::Rect::from_min_max(avail.min, egui::pos2(avail.max.x, split_y));
    let bar = egui::Rect::from_min_max(egui::pos2(avail.min.x, split_y), egui::pos2(avail.max.x, split_y + gap));
    let bottom = egui::Rect::from_min_max(egui::pos2(avail.min.x, split_y + gap), avail.max);
    let r = ui.interact(bar, id, egui::Sense::drag());
    if r.dragged() {
        *bottom_h = (*bottom_h - r.drag_delta().y).clamp(90.0, max);
    }
    let active = r.hovered() || r.dragged();
    if active {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    }
    let stroke = if active {
        Stroke::new(2.0, of(ui).accent)
    } else if graphite() {
        Stroke::NONE
    } else {
        ui.visuals().widgets.noninteractive.bg_stroke
    };
    ui.painter().hline(bar.x_range(), bar.center().y, stroke);
    ui.advance_cursor_after_rect(avail);
    (top, bottom)
}

/// Horizontal padding of the window chrome (menu bar, sidebar, status bar).
pub const CHROME_PAD: i8 = 12;
/// Padding inside content areas (toolbars, result headers).
pub const CONTENT_PAD: i8 = 8;

/// Hairline colour shared by every divider.
pub fn line(ui: &egui::Ui) -> Color32 {
    ui.visuals().widgets.noninteractive.bg_stroke.color
}

/// A dialog: centred, 20 px padding, the large window radius.
pub fn modal(id: impl std::hash::Hash + std::fmt::Debug, ctx: &egui::Context) -> egui::Modal {
    egui::Modal::new(egui::Id::unique(id)).frame(dialog_frame(ctx))
}

/// Tab bar and tab body styled from the same palette as the rest of the app.
pub fn dock_style(ui: &egui::Ui) -> egui_dock::Style {
    let v = ui.visuals();
    let p = of(ui);
    let fg = v.widgets.noninteractive.fg_stroke.color;
    let chrome = v.panel_fill;
    let content = v.window_fill;
    let mut s = egui_dock::Style::from_egui(ui.style());
    s.main_surface_border_stroke = Stroke::NONE;
    s.dock_area_padding = None;
    s.tab_bar.bg_fill = chrome;
    s.tab_bar.height = 34.0;
    s.tab_bar.hline_color = line(ui);
    s.tab_bar.corner_radius = CornerRadius::ZERO;
    s.tab_bar.inner_margin = egui::Margin { left: 6, right: 6, top: 4, bottom: 0 };
    // the overflow scroll bar sat on the tabs and pushed the content down; the wheel still scrolls
    s.tab_bar.show_scroll_bar_on_overflow = false;
    s.tab.spacing = 2.0;
    s.tab.hline_below_active_tab_name = false;
    let tab = |bg: Color32, text: Color32, outline: Color32| egui_dock::TabInteractionStyle {
        outline_color: outline,
        corner_radius: CornerRadius { nw: 6, ne: 6, sw: 0, se: 0 },
        bg_fill: bg,
        text_color: text,
    };
    s.tab.inactive = tab(chrome, p.muted, Color32::TRANSPARENT);
    s.tab.inactive_with_kb_focus = tab(chrome, fg, p.accent);
    s.tab.hovered = tab(v.widgets.hovered.weak_bg_fill, fg, Color32::TRANSPARENT);
    s.tab.active = tab(content, fg, line(ui));
    s.tab.active_with_kb_focus = tab(content, fg, p.accent);
    s.tab.focused = tab(content, fg, line(ui));
    s.tab.focused_with_kb_focus = tab(content, fg, p.accent);
    s.tab.tab_body.bg_fill = content;
    s.tab.tab_body.stroke = Stroke::NONE;
    s.tab.tab_body.corner_radius = CornerRadius::ZERO;
    s.tab.tab_body.inner_margin = egui::Margin::ZERO;
    s.separator.color_idle = line(ui);
    s.separator.color_hovered = p.accent;
    s.separator.color_dragged = p.accent;
    s.separator.width = 1.0;
    s.buttons.close_tab_color = p.muted;
    s.buttons.close_tab_active_color = fg;
    s.buttons.close_tab_bg_fill = v.widgets.hovered.weak_bg_fill;
    s.overlay.selection_color = p.cell_sel;
    if graphite() {
        // tabs stand on the ground, the open one is part of its sheet
        s.tab_bar.height = 36.0;
        s.tab_bar.hline_color = Color32::TRANSPARENT;
        s.tab_bar.inner_margin = egui::Margin { left: 12, right: 8, top: 0, bottom: 0 };
        s.tab.spacing = 4.0;
        s.tab.tab_body.bg_fill = chrome;
        let round = CornerRadius { nw: 8, ne: 8, sw: 0, se: 0 };
        for t in [&mut s.tab.active, &mut s.tab.focused] {
            t.outline_color = Color32::TRANSPARENT;
            t.text_color = v.strong_text_color();
        }
        for t in [
            &mut s.tab.active,
            &mut s.tab.focused,
            &mut s.tab.inactive,
            &mut s.tab.hovered,
            &mut s.tab.active_with_kb_focus,
            &mut s.tab.focused_with_kb_focus,
            &mut s.tab.inactive_with_kb_focus,
        ] {
            t.corner_radius = round;
        }
        s.separator.width = 8.0;
        s.separator.color_idle = chrome;
        s.separator.color_hovered = line(ui);
        s.separator.color_dragged = line(ui);
    }
    s
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum WinButton {
    Minimize,
    Maximize,
    Close,
}

/// Window buttons left and right of the title bar, from GNOME's
/// `button-layout` (e.g. "appmenu:minimize,maximize,close").
pub fn window_buttons() -> (Vec<WinButton>, Vec<WinButton>) {
    // macOS draws its own traffic lights
    if cfg!(target_os = "macos") {
        return (Vec::new(), Vec::new());
    }
    let layout = gsetting_of("org.gnome.desktop.wm.preferences", "button-layout").unwrap_or_else(|| ":minimize,maximize,close".into());
    parse_buttons(&layout)
}

fn parse_buttons(layout: &str) -> (Vec<WinButton>, Vec<WinButton>) {
    let side = |s: &str| {
        s.split(',')
            .filter_map(|b| match b.trim() {
                "minimize" => Some(WinButton::Minimize),
                "maximize" => Some(WinButton::Maximize),
                "close" => Some(WinButton::Close),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let (l, r) = layout.split_once(':').unwrap_or(("", layout));
    (side(l), side(r))
}

/// A round window button in the title bar.
pub fn window_button(ui: &mut egui::Ui, b: WinButton, maximized: bool) -> egui::Response {
    let (glyph, label) = match b {
        WinButton::Minimize => (egui_phosphor::bold::MINUS, "Minimize"),
        WinButton::Maximize if maximized => (egui_phosphor::bold::CORNERS_IN, "Restore"),
        WinButton::Maximize => (egui_phosphor::bold::CORNERS_OUT, "Maximize"),
        WinButton::Close => (egui_phosphor::bold::X, "Close"),
    };
    let (_, r) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::click());
    round_button(ui, r, glyph, label)
}

/// A 24 px round icon button painted over `r`, with a hover that fades.
fn round_button(ui: &egui::Ui, r: egui::Response, glyph: &str, label: &str) -> egui::Response {
    // the menu bar blanks button fills in its local style; use the app's
    let style = ui.ctx().global_style();
    let v = &style.visuals;
    own_hover(ui.ctx(), r.id);
    let t = hover_fade(ui.ctx(), r.id, r.hovered());
    let bg = if r.is_pointer_button_down_on() {
        v.widgets.active.weak_bg_fill
    } else if graphite() {
        v.widgets.inactive.weak_bg_fill.gamma_multiply(t)
    } else {
        v.widgets.inactive.weak_bg_fill.lerp_to_gamma(v.widgets.hovered.weak_bg_fill, t)
    };
    let fg = if r.enabled() { v.widgets.noninteractive.fg_stroke.color } else { v.weak_text_color() };
    ui.painter().circle_filled(r.rect.center(), 12.0, bg);
    ui.painter().text(r.rect.center(), egui::Align2::CENTER_CENTER, glyph, egui::FontId::proportional(13.0), fg);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    r.on_hover_text(label)
}

/// The frame of every dialog and window.
pub fn dialog_frame(ctx: &egui::Context) -> egui::Frame {
    egui::Frame::popup(&ctx.global_style()).inner_margin(egui::Margin::same(20)).corner_radius(CornerRadius::same(12))
}

/// Height left for what scrolls in a dialog, under its title and over its buttons.
pub fn dialog_room(ctx: &egui::Context) -> f32 {
    (ctx.content_rect().height() - 120.0).max(160.0)
}

/// The top of every dialog and window: the title on the left and a round close
/// button in the frame's top-right corner. True when the close button was clicked.
pub fn title_bar(ui: &mut egui::Ui, title: impl Into<egui::RichText>, closable: bool) -> bool {
    let heading = ui.heading(title);
    // last frame's size of the window gives the corner without widening an auto-sized one
    let Some(area) = egui::AreaState::load(ui.ctx(), ui.layer_id().id).filter(|a| a.size.is_some()) else { return false };
    let center = egui::pos2(area.rect().right() - 20.0 - 13.0, heading.rect.center().y);
    let rect = egui::Rect::from_center_size(center, egui::vec2(26.0, 26.0));
    let sense = if closable { egui::Sense::click() } else { egui::Sense::hover() };
    let r = ui.interact(rect, ui.scope_id().with("title_bar_close"), sense);
    let r = round_button(ui, r, egui_phosphor::bold::X, "Close");
    closable && r.clicked()
}

/// A square-ish link tile: an icon over a short label, the widget's hover look behind both.
pub fn tile(ui: &mut egui::Ui, icon: &str, label: &str) -> egui::Response {
    let (rect, r) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 58.0), egui::Sense::click());
    let w = ui.style().interact(&r);
    let p = ui.painter();
    p.rect(rect, 10.0, w.weak_bg_fill, w.bg_stroke, egui::StrokeKind::Inside);
    let accent = of(ui).accent;
    p.text(rect.center_top() + egui::vec2(0.0, 20.0), egui::Align2::CENTER_CENTER, icon, egui::FontId::proportional(20.0), accent);
    p.text(rect.center_bottom() - egui::vec2(0.0, 15.0), egui::Align2::CENTER_CENTER, label, egui::FontId::proportional(12.0), w.text_color());
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Link, true, label));
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// One key drawn as a keycap: a raised rounded key with a darker lower edge.
pub fn keycap(ui: &mut egui::Ui, key: &str) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(key.to_string(), semibold(11.5), Color32::PLACEHOLDER);
    let size = egui::vec2((galley.size().x + 14.0).max(24.0), 24.0);
    let (rect, r) = ui.allocate_exact_size(size, egui::Sense::hover());
    paint_keycap(ui.painter(), rect, galley, ui.visuals().dark_mode);
    r
}

/// A small keycap with its left edge and centre line at `at`, for hints inside fields and text.
pub fn keycap_at(p: &egui::Painter, at: egui::Pos2, key: &str, dark: bool) -> egui::Rect {
    let galley = p.layout_no_wrap(key.to_string(), semibold(10.5), Color32::PLACEHOLDER);
    let rect = egui::Rect::from_min_size(at - egui::vec2(0.0, 10.0), egui::vec2(galley.size().x + 12.0, 20.0));
    paint_keycap(p, rect, galley, dark);
    rect
}

fn paint_keycap(p: &egui::Painter, rect: egui::Rect, galley: Arc<egui::Galley>, dark: bool) {
    let (face, edge, base, fg) = if graphite() {
        let t = tone(dark);
        (t.raised, t.edge, if dark { rgb(0x0C0B0A) } else { t.edge }, t.text)
    } else if dark {
        (Color32::from_rgb(0x2E, 0x32, 0x39), Color32::from_rgb(0x4A, 0x4F, 0x57), Color32::from_rgb(0x0D, 0x0E, 0x11), Color32::from_rgb(0xE6, 0xE8, 0xEB))
    } else {
        (Color32::WHITE, Color32::from_rgb(0xBF, 0xC5, 0xCD), Color32::from_rgb(0xA3, 0xAA, 0xB4), Color32::from_rgb(0x0F, 0x17, 0x2A))
    };
    let cap = egui::Rect::from_min_max(rect.min, rect.max - egui::vec2(0.0, 3.0));
    p.rect_filled(cap.translate(egui::vec2(0.0, 3.0)), 5.0, base);
    p.rect(cap, 5.0, face, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
    p.galley(cap.center() - galley.size() / 2.0, galley, fg);
}

/// Key combinations as keycaps: "Ctrl+Shift+Enter / F5" gives three keys, "or", one key.
pub fn key_combo(ui: &mut egui::Ui, combo: &str) {
    let muted = of(ui).muted;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for (i, alt) in keys(combo).split(" / ").enumerate() {
            if i > 0 {
                ui.label(egui::RichText::new("or").color(muted));
            }
            for (j, k) in alt.split('+').enumerate() {
                if j > 0 {
                    ui.label(egui::RichText::new("+").color(muted));
                }
                keycap(ui, k);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_layouts() {
        use WinButton::*;
        assert_eq!(parse_buttons("appmenu:minimize,maximize,close"), (vec![], vec![Minimize, Maximize, Close]));
        assert_eq!(parse_buttons("close,minimize,maximize:appmenu"), (vec![Close, Minimize, Maximize], vec![]));
        assert_eq!(parse_buttons(":close"), (vec![], vec![Close]));
    }

    #[test]
    fn oled_is_dark_on_pure_black() {
        let ctx = egui::Context::default();
        for design in [Design::Original, Design::Graphite] {
            for (theme, black) in [(ThemePref::Dark, false), (ThemePref::Oled, true), (ThemePref::Dark, false)] {
                apply(&ctx, &Settings { design, theme, ..Default::default() });
                assert_eq!(ctx.options(|o| o.theme_preference), ThemePreference::Dark);
                assert_eq!(ctx.style_of(Theme::Dark).visuals.panel_fill == Color32::BLACK, black, "{design:?} {theme:?}");
                // code stays readable while it runs
                for (dark, style) in [(true, Theme::Dark), (false, Theme::Light)] {
                    let (p, v) = (pal(dark), ctx.style_of(style).visuals.clone());
                    let ground = if graphite() { v.window_fill } else { v.extreme_bg_color }.blend(p.running);
                    for (i, c) in [v.text_color(), p.keyword, p.string, p.comment, p.number, p.bind, p.function].into_iter().enumerate() {
                        let light = |c: Color32| {
                            let [r, g, b, _] = egui::Rgba::from(c).to_array();
                            0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05
                        };
                        let ratio = (light(c) / light(ground)).max(light(ground) / light(c));
                        assert!(ratio >= 4.5, "{design:?} {theme:?} dark {dark}, colour {i}: {ratio}");
                    }
                }
            }
        }
    }

    #[test]
    fn text_and_icons_sit_in_the_middle() {
        for design in [Design::Original, Design::Graphite] {
            let ctx = egui::Context::default();
            install_fonts(&ctx, &Settings { design, ..Default::default() });
            let mut out = ctx.run_ui(Default::default(), |ui| {
                for font in [FontId::proportional(13.0), semibold(13.0), mono(13.0)] {
                    for text in ["H", egui_phosphor::regular::PLUS] {
                        let g = ui.painter().layout_no_wrap(text.into(), font.clone(), Color32::WHITE);
                        assert_eq!(g.size().y.round(), 16.0);
                        let off = g.mesh_bounds.center().y - g.rect.center().y;
                        assert!(off.abs() <= 0.5, "{design:?} {font:?} {text:?}: {off}");
                    }
                }
            });
            out.textures_delta.clear();
        }
    }

    #[test]
    fn scans_bundled_fonts() {
        let fonts = scan_fonts(&[PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/fonts")]);
        let names: Vec<&str> = fonts.iter().map(|f| f.family.as_str()).collect();
        assert_eq!(names, ["Inter", "JetBrains Mono"]);
        let (inter, mono) = (&fonts[0], &fonts[1]);
        assert!(inter.regular.file.ends_with("Inter-Regular.ttf") && !inter.mono);
        assert!(inter.semibold.as_ref().is_some_and(|f| f.file.ends_with("Inter-SemiBold.ttf")));
        assert!(mono.mono && mono.semibold.is_none());
    }
}
