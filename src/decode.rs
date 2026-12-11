//! Décodage d'un fichier image vers un buffer RGBA 8 bits.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use image::{DynamicImage, ImageDecoder, ImageReader};

use crate::config::RawMode;

/// Extensions reconnues (HEIF et AVIF via le crate `heic`, les autres via le crate `image`), en
/// plus de celles des photos RAW (voir `is_raw`).
pub const EXTENSIONS: &[&str] = &[
    "heic", "heif", "hif", "avif", "jpg", "jpeg", "png", "gif", "bmp", "webp", "tif", "tiff",
];

pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// Taille réelle de la photo (avant une éventuelle réduction pour le GPU).
    pub original_size: [u32; 2],
    /// Profil couleur d'origine (converti en sRGB pour l'affichage).
    pub color_profile: Option<String>,
    /// Photo RAW : rendu obtenu (le développement remplace un aperçu intégré absent).
    pub raw: Option<RawMode>,
    pub elapsed: Duration,
}

impl DecodedImage {
    fn fit_within(&mut self, max_side: u32) {
        if self.width <= max_side && self.height <= max_side {
            return;
        }
        let ratio = max_side as f64 / self.width.max(self.height) as f64;
        let w = ((self.width as f64 * ratio).round() as u32).max(1);
        let h = ((self.height as f64 * ratio).round() as u32).max(1);
        let Some(buf) = image::RgbaImage::from_raw(self.width, self.height, std::mem::take(&mut self.rgba)) else {
            return;
        };
        let resized = image::imageops::resize(&buf, w, h, image::imageops::FilterType::Triangle);
        self.width = w;
        self.height = h;
        self.rgba = resized.into_raw();
    }
}

/// Réduction de qualité (Lanczos3) aux dimensions exactes d'affichage, plus nette que le
/// filtrage de la carte graphique. `None` si les dimensions sont invalides.
pub fn lanczos_resize(img: &DecodedImage, width: u32, height: u32) -> Option<Vec<u8>> {
    use fast_image_resize::images::{Image, ImageRef};
    use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};

    let src = ImageRef::new(img.width, img.height, &img.rgba, PixelType::U8x4).ok()?;
    let mut dst = Image::new(width, height, PixelType::U8x4);
    // Alpha non prémultiplié (comme la texture egui) : le crate s'occupe de la (dé)multiplication.
    let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3));
    Resizer::new().resize(&src, &mut dst, &options).ok()?;
    Some(dst.into_vec())
}

pub fn is_supported(path: &Path) -> bool {
    is_raw(path)
        || path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// Photo RAW d'un appareil (CR2, CR3, NEF, ARW, RAF, DNG…), d'après son extension : ces formats
/// n'ont pas de signature commune (beaucoup sont des TIFF, dont le crate `image` ne lirait que la
/// vignette).
pub fn is_raw(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        rawler::decoders::supported_extensions()
            .iter()
            .any(|raw| raw.eq_ignore_ascii_case(e))
    })
}

/// Extensions RAW, pour le filtre du sélecteur de fichier.
pub fn raw_extensions() -> Vec<String> {
    rawler::decoders::supported_extensions()
        .iter()
        .map(|e| e.to_ascii_lowercase())
        .collect()
}

/// Annulation d'un décodage devenu inutile (image passée avant d'être affichée).
#[derive(Default)]
pub struct Cancel(AtomicBool);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    fn bail_if_cancelled(&self) -> Result<(), String> {
        if self.is_cancelled() {
            Err(tr!("décodage annulé", "decoding canceled"))
        } else {
            Ok(())
        }
    }
}

impl heic::Stop for Cancel {
    fn check(&self) -> Result<(), heic::StopReason> {
        if self.is_cancelled() {
            Err(heic::StopReason::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// Décode `path` en RGBA sRGB, réduit si un côté dépasse `max_side` (taille max d'une texture GPU) ;
/// `raw` : rendu voulu d'une photo RAW.
pub fn decode_file(path: &Path, max_side: u32, cancel: &Cancel, raw: RawMode) -> Result<DecodedImage, String> {
    let start = Instant::now();
    let data = std::fs::read(path).map_err(|e| tr!("Lecture impossible : {e}", "Cannot read the file: {e}"))?;
    cancel.bail_if_cancelled()?;

    // On se fie aux octets plutôt qu'à l'extension : certains .jpg exportés
    // depuis un iPhone sont en réalité des HEIC (et inversement).
    let ((width, height, mut rgba, profile), raw) = if looks_like_heif(&data) {
        (decode_heif(&data, cancel)?, None)
    } else if is_raw(path) {
        let (decoded, rendered) = decode_raw(&data, raw, cancel)?;
        (decoded, Some(rendered))
    } else {
        (decode_other(&data)?, None)
    };
    cancel.bail_if_cancelled()?;
    let color_profile = profile.and_then(|p| to_srgb(&mut rgba, &p));

    let mut img = DecodedImage {
        width,
        height,
        rgba,
        original_size: [width, height],
        color_profile,
        raw,
        elapsed: Duration::ZERO,
    };
    img.fit_within(max_side);
    img.elapsed = start.elapsed();
    Ok(img)
}

/// Espace couleur source déclaré par le fichier.
enum SourceProfile {
    Icc(Vec<u8>),
    /// HEIF sans ICC mais avec des primaires CICP Display P3 (code 12).
    DisplayP3,
    /// Pixels déjà convertis en sRGB par le décodeur (photo HDR) : nom affiché.
    Converted(String),
}

/// Convertit les pixels en sRGB (ce qu'attend l'affichage) depuis le profil du fichier :
/// sans ça, une photo iPhone en Display P3 paraît terne. Retourne le nom du profil,
/// ou `None` si aucune conversion n'a été faite.
fn to_srgb(rgba: &mut Vec<u8>, source: &SourceProfile) -> Option<String> {
    use moxcms::{ColorProfile, Layout, TransformOptions};
    use rayon::prelude::*;

    let (profile, name) = match source {
        SourceProfile::Icc(icc) => {
            let profile = ColorProfile::new_from_slice(icc).ok()?;
            let name = profile_name(&profile).unwrap_or_else(|| tr!("ICC intégré", "embedded ICC"));
            (profile, name)
        }
        SourceProfile::DisplayP3 => (ColorProfile::new_display_p3(), "Display P3".to_owned()),
        SourceProfile::Converted(name) => return Some(name.clone()),
    };
    // Déjà en sRGB : rien à faire.
    if name.to_ascii_lowercase().contains("srgb") {
        return Some(name);
    }
    let transform = profile
        .create_transform_8bit(
            Layout::Rgba,
            &ColorProfile::new_srgb(),
            Layout::Rgba,
            TransformOptions::default(),
        )
        .ok()?;
    let mut out = vec![0u8; rgba.len()];
    const CHUNK: usize = 4 * 64 * 1024;
    let ok = rgba
        .par_chunks(CHUNK)
        .zip(out.par_chunks_mut(CHUNK))
        .all(|(src, dst)| transform.transform(src, dst).is_ok());
    if !ok {
        return None;
    }
    *rgba = out;
    Some(tr!("{name} (converti en sRGB)", "{name} (converted to sRGB)"))
}

fn profile_name(profile: &moxcms::ColorProfile) -> Option<String> {
    use moxcms::ProfileText;
    let text = match profile.description.as_ref()? {
        ProfileText::PlainString(s) => s.clone(),
        ProfileText::Localizable(v) => v.first()?.value.clone(),
        ProfileText::Description(d) => d.ascii_string.clone(),
    };
    let text = text.trim_matches(char::from(0)).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

/// Détecte un conteneur ISOBMFF de type HEIF (`ftyp` + brand heic/heix/avif/mif1...).
fn looks_like_heif(data: &[u8]) -> bool {
    if data.len() < 12 || &data[4..8] != b"ftyp" {
        return false;
    }
    let box_len = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
    let end = box_len.clamp(12, data.len().min(256));
    // major brand (8..12) puis compatible brands à partir de 16
    std::iter::once(&data[8..12])
        .chain(
            data.get(16..end)
                .unwrap_or(&[])
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| &c[..]),
        )
        .any(|brand| {
            matches!(
                brand,
                b"heic" | b"heix" | b"heim" | b"heis" | b"hevc" | b"hevx" | b"avif" | b"avis" | b"mif1" | b"msf1"
            )
        })
}

type Decoded = (u32, u32, Vec<u8>, Option<SourceProfile>);

fn decode_heif(data: &[u8], cancel: &Cancel) -> Result<Decoded, String> {
    let info = heic::ImageInfo::from_bytes(data).ok();
    // Codes CICP de la fonction de transfert : 16 = PQ (SMPTE ST 2084), 18 = HLG.
    match info.as_ref().map(|i| i.transfer_characteristics) {
        Some(16) => return decode_hdr(data, cancel, "PQ"),
        Some(18) => return decode_hdr(data, cancel, "HLG"),
        _ => {}
    }
    let decoder = heic::DecoderConfig::new();
    let out = decoder
        .decode_request(data)
        .with_output_layout(heic::PixelLayout::Rgba8)
        .with_stop(cancel)
        .decode()
        .map_err(|e| tr!("Décodage HEIF impossible : {e}", "Cannot decode the HEIF image: {e}"))?;
    let profile = match decoder.extract_icc(data) {
        Ok(Some(icc)) => Some(SourceProfile::Icc(icc)),
        _ => info
            .filter(|info| info.color_primaries == 12)
            .map(|_| SourceProfile::DisplayP3),
    };
    Ok((out.width, out.height, out.data, profile))
}

/// Photo HDR (fonction de transfert PQ ou HLG, couleurs souvent BT.2020) : décodée en 16 bits
/// avec ses informations de couleur, puis ramenée à une image SDR (sRGB) par la conversion
/// normalisée de `zenpixels-convert` : blanc de référence à 203 cd/m² (BT.2408), hautes lumières
/// compressées (tone mapping BT.2446 méthode A), couleurs ramenées dans la gamme sRGB : l'affichage
/// reste SDR. L'annulation n'est vérifiée qu'avant et après le décodage (fichiers rares).
fn decode_hdr(data: &[u8], cancel: &Cancel, transfer: &str) -> Result<Decoded, String> {
    use std::borrow::Cow;
    use zencodec::decode::{Decode, DecodeJob, DecoderConfig};
    use zenpixels_convert::{ConvertExt, ConvertPolicy, PixelFormat};

    let error = |e: &dyn std::fmt::Display| tr!("Décodage HDR impossible : {e}", "Cannot decode the HDR image: {e}");
    cancel.bail_if_cancelled()?;
    let output = heic::HeicDecoderConfig::new()
        .with_orientation(zencodec::OrientationHint::Correct)
        .job()
        // 16 bits par composante ; le décodeur remplace l'étiquette sRGB de ce format par les
        // couleurs réelles du fichier (BT.2020, PQ…).
        .decoder(Cow::Borrowed(data), &[PixelFormat::RGBA16_SRGB])
        .and_then(|decoder| decoder.decode())
        .map_err(|e| error(&e))?;
    cancel.bail_if_cancelled()?;
    let sdr = output
        .pixels()
        .convert_to(&PixelFormat::RGBA8_SRGB, &ConvertPolicy::display_sdr_bt2408())
        .map_err(|e| error(&e))?;
    let (width, height) = (sdr.width(), sdr.height());
    let rgba = (0..height)
        .flat_map(|y| sdr.row(y)[..width as usize * 4].iter().copied())
        .collect();
    let name = tr!("HDR {transfer} (converti en SDR)", "HDR {transfer} (converted to SDR)");
    Ok((width, height, rgba, Some(SourceProfile::Converted(name))))
}

fn decode_other(data: &[u8]) -> Result<Decoded, String> {
    let reader = ImageReader::new(std::io::Cursor::new(data))
        .with_guessed_format()
        .map_err(|e| unknown_format(&e))?;
    let mut decoder = reader.into_decoder().map_err(|e| unknown_format(&e))?;
    let orientation = decoder.orientation().ok();
    let profile = decoder.icc_profile().ok().flatten().map(SourceProfile::Icc);
    let mut img = DynamicImage::from_decoder(decoder)
        .map_err(|e| tr!("Décodage impossible : {e}", "Cannot decode the image: {e}"))?;
    if let Some(o) = orientation {
        img.apply_orientation(o);
    }
    let rgba = img.into_rgba8();
    Ok((rgba.width(), rgba.height(), rgba.into_raw(), profile))
}

/// Photo RAW, et le rendu obtenu. Aperçu intégré : l'image JPEG que l'appareil a développée
/// lui-même (ses couleurs et réglages), quasi instantanée. Développement : celui des données du
/// capteur par `rawler` (dématriçage, balance des blancs, couleurs sRGB), puis exposition et
/// courbe de tons (`tone_map`) ; plus lent, mais toujours en pleine résolution, il sert aussi
/// quand l'aperçu manque.
fn decode_raw(data: &[u8], mode: RawMode, cancel: &Cancel) -> Result<(Decoded, RawMode), String> {
    use rawler::decoders::RawDecodeParams;
    use rawler::imgop::develop::{Intermediate, ProcessingStep, RawDevelop};

    let raw_error = |e: &dyn std::fmt::Display| tr!("Photo RAW illisible : {e}", "Unreadable RAW photo: {e}");
    let source = rawler::rawsource::RawSource::new_from_slice(data);
    let decoder = rawler::get_decoder(&source).map_err(|e| raw_error(&e))?;
    let params = RawDecodeParams::default();
    // Aperçu en pleine taille de préférence, sinon l'aperçu réduit.
    let preview = match mode {
        RawMode::Preview => decoder
            .full_image(&source, &params)
            .ok()
            .flatten()
            .or_else(|| decoder.preview_image(&source, &params).ok().flatten()),
        RawMode::Develop => None,
    };
    let (mut img, rendered) = match preview {
        Some(img) => (img, RawMode::Preview),
        None => {
            cancel.bail_if_cancelled()?;
            let raw = decoder.raw_image(&source, &params, false).map_err(|e| raw_error(&e))?;
            // Toutes les étapes de `rawler` sauf la dernière (gamma sRGB) : `tone_map` part des
            // valeurs linéaires.
            let steps = [
                ProcessingStep::Rescale,
                ProcessingStep::Demosaic,
                ProcessingStep::FujiRotate,
                ProcessingStep::CropActiveArea,
                ProcessingStep::WhiteBalance,
                ProcessingStep::Calibrate,
                ProcessingStep::CropDefault,
            ];
            let developed = RawDevelop::new_with(&steps)
                .develop_intermediate(&raw)
                .map_err(|e| raw_error(&e))?;
            let (width, height, rgb) = match developed {
                Intermediate::ThreeColor(p) => (p.width, p.height, p.data),
                Intermediate::Monochrome(p) => (p.width, p.height, p.data.into_iter().map(|v| [v; 3]).collect()),
                // Quatre canaux : ramenés à trois par la balance des blancs.
                Intermediate::FourColor(_) => {
                    return Err(tr!(
                        "Photo RAW illisible : couleurs non prises en charge",
                        "Unreadable RAW photo: unsupported colors"
                    ));
                }
            };
            let rgba = image::RgbaImage::from_raw(width as u32, height as u32, tone_map(&rgb))
                .ok_or_else(|| raw_error(&tr!("dimensions incohérentes", "inconsistent dimensions")))?;
            (DynamicImage::ImageRgba8(rgba), RawMode::Develop)
        }
    };
    // L'aperçu comme les données du capteur sont stockés tels que pris : l'orientation est dans
    // les métadonnées de la photo.
    let orientation = decoder
        .raw_metadata(&source, &params)
        .ok()
        .and_then(|m| m.exif.orientation)
        .and_then(|o| u8::try_from(o).ok())
        .and_then(image::metadata::Orientation::from_exif);
    if let Some(orientation) = orientation {
        img.apply_orientation(orientation);
    }
    let rgba = img.into_rgba8();
    Ok(((rgba.width(), rgba.height(), rgba.into_raw(), None), rendered))
}

/// Part des pixels les plus clairs qui touchent le blanc après l'exposition automatique.
const WHITE_PERCENTILE: f32 = 0.01;
/// Exposition automatique bornée : de 0 à +3 IL (une scène sombre le reste).
const MAX_GAIN: f32 = 8.0;
/// Force de la courbe en S (contraste), entre 0 (aucune) et 1.
const CONTRAST: f32 = 0.3;

/// Valeurs linéaires (sRGB) → RGBA 8 bits, à la manière des développeurs RAW courants :
/// exposition calée pour que les 1 % de pixels les plus clairs touchent le blanc (les données
/// du capteur, sans la correction que l'appareil applique à son aperçu, sont nettement plus
/// sombres), gamma sRGB, puis une courbe en S douce pour le contraste.
fn tone_map(rgb: &[[f32; 3]]) -> Vec<u8> {
    use rayon::prelude::*;

    // Valeur au-dessus de laquelle se trouvent les 1 % de pixels les plus clairs (canal le plus
    // haut), estimée sur un échantillon : un histogramme de 0 à 2 suffit (au-delà, déjà blanc).
    const BINS: usize = 4096;
    let mut histogram = [0u32; BINS];
    let sample: Vec<f32> = rgb.iter().step_by(7).map(|p| p[0].max(p[1]).max(p[2])).collect();
    for v in &sample {
        histogram[((v / 2.0 * BINS as f32) as usize).min(BINS - 1)] += 1;
    }
    let mut above = 0;
    let limit = (sample.len() as f32 * WHITE_PERCENTILE) as u32;
    let white_bin = (0..BINS)
        .rev()
        .find(|&bin| {
            above += histogram[bin];
            above > limit
        })
        .unwrap_or(BINS - 1);
    let white = (white_bin + 1) as f32 / BINS as f32 * 2.0;
    let gain = (1.0 / white).clamp(1.0, MAX_GAIN);

    let curve = |linear: f32| {
        let v = srgb_gamma((linear * gain).clamp(0.0, 1.0));
        let s = v * v * (3.0 - 2.0 * v);
        let out = v + CONTRAST * (s - v);
        (out * 255.0).round() as u8
    };
    rgb.par_iter()
        .flat_map_iter(|[r, g, b]| [curve(*r), curve(*g), curve(*b), 255])
        .collect()
}

/// Courbe de transfert sRGB (valeur linéaire de 0 à 1 → valeur affichée).
fn srgb_gamma(v: f32) -> f32 {
    if v <= 0.003_130_8 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

fn unknown_format(e: &impl std::fmt::Display) -> String {
    tr!("Format non reconnu : {e}", "Unknown format: {e}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_heif_brands() {
        let mut heic = vec![0, 0, 0, 24];
        heic.extend_from_slice(b"ftypheic\0\0\0\0mif1heic");
        assert!(looks_like_heif(&heic));

        let mut mif1_only = vec![0, 0, 0, 20];
        mif1_only.extend_from_slice(b"ftypXXXX\0\0\0\0mif1");
        assert!(looks_like_heif(&mif1_only));

        let mut avif = vec![0, 0, 0, 20];
        avif.extend_from_slice(b"ftypavif\0\0\0\0avif");
        assert!(looks_like_heif(&avif));

        assert!(!looks_like_heif(b"\xFF\xD8\xFF\xE0 jpeg data"));
        let mut mp4 = vec![0, 0, 0, 20];
        mp4.extend_from_slice(b"ftypisom\0\0\0\0mp41");
        assert!(!looks_like_heif(&mp4));
    }

    #[test]
    fn display_p3_is_converted_to_more_saturated_srgb() {
        // Un orange en P3 interprété tel quel en sRGB paraît terne : une fois converti,
        // le rouge monte et le bleu descend.
        let mut px = vec![200, 100, 50, 255];
        let name = to_srgb(&mut px, &SourceProfile::DisplayP3).unwrap();
        assert!(name.starts_with("Display P3"));
        assert!(px[0] > 200 && px[2] < 50, "{px:?}");
        assert_eq!(px[3], 255);
    }

    #[test]
    fn lanczos_keeps_flat_colors_and_target_size() {
        let img = DecodedImage {
            width: 400,
            height: 300,
            rgba: [10, 120, 230, 255].repeat(400 * 300),
            original_size: [400, 300],
            color_profile: None,
            raw: None,
            elapsed: Duration::ZERO,
        };
        let out = lanczos_resize(&img, 123, 77).unwrap();
        assert_eq!(out.len(), 123 * 77 * 4);
        assert!(out.as_chunks::<4>().0.iter().all(|p| *p == [10, 120, 230, 255]));
    }

    #[test]
    fn embedded_icc_profile_is_used() {
        let icc = moxcms::ColorProfile::new_display_p3().encode().unwrap();
        let mut a = vec![200, 100, 50, 255];
        let mut b = a.clone();
        to_srgb(&mut a, &SourceProfile::Icc(icc)).unwrap();
        to_srgb(&mut b, &SourceProfile::DisplayP3).unwrap();
        assert_eq!(a, b);
    }

    /// `HEIC_SAMPLE=/chemin/photo.heic cargo test -- --ignored`
    #[test]
    #[ignore]
    fn decodes_sample_file() {
        // Sans photo HEIC (test d'une photo RAW seule, voir ci-dessous) : rien à vérifier.
        let Ok(path) = std::env::var("HEIC_SAMPLE") else { return };
        let img = decode_file(Path::new(&path), u32::MAX, &Cancel::default(), RawMode::Preview).unwrap();
        assert_eq!(img.rgba.len(), (img.width * img.height * 4) as usize);
        // Un décodage annulé s'arrête au lieu d'aller au bout.
        let cancel = Cancel::default();
        cancel.cancel();
        let data = std::fs::read(&path).unwrap();
        let err = decode_heif(&data, &cancel).err().expect("décodage annulé attendu");
        // Arrêt par le décodeur, ou par la visionneuse avant le décodage (photo HDR).
        assert!(err.contains("cancelled") || err.contains("annulé"), "{err}");
        println!(
            "{}x{} en {:?}, profil : {:?}",
            img.width, img.height, img.elapsed, img.color_profile
        );
    }

    /// `RAW_SAMPLE=/chemin/photo.cr3 cargo test -- --ignored` : les deux rendus.
    #[test]
    #[ignore]
    fn decodes_raw_sample_file() {
        let Ok(path) = std::env::var("RAW_SAMPLE") else { return };
        let path = Path::new(&path);
        assert!(is_raw(path), "extension RAW attendue : {}", path.display());
        let decode = |mode| decode_file(path, u32::MAX, &Cancel::default(), mode).unwrap();
        let (preview, developed) = (decode(RawMode::Preview), decode(RawMode::Develop));
        for img in [&preview, &developed] {
            assert_eq!(img.rgba.len(), (img.width * img.height * 4) as usize);
        }
        // Le développement donne toujours les données du capteur, au moins aussi grandes que
        // l'aperçu ; l'aperçu peut lui-même venir d'un développement s'il manque.
        assert_eq!(developed.raw, Some(RawMode::Develop));
        assert!(developed.width >= preview.width && developed.height >= preview.height);
        for (name, img) in [("aperçu", &preview), ("développement", &developed)] {
            println!(
                "{name} ({:?}) : {}x{} en {:?}",
                img.raw, img.width, img.height, img.elapsed
            );
        }
    }
}
