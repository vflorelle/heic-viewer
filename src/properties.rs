//! Contenu de la fenêtre « Propriétés de l'image » : infos fichier + métadonnées EXIF
//! (lisibles aussi pour les HEIC, ce que l'Explorateur Windows ne sait pas faire sans
//! l'extension HEIF).

use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use exif::{In, Tag, Value};

use crate::decode::{DecodedImage, is_raw};

pub struct Properties {
    /// Champs principaux (libellé, valeur).
    pub summary: Vec<(String, String)>,
    /// Coordonnées GPS en degrés décimaux, si présentes.
    pub gps: Option<(f64, f64)>,
    /// Métadonnées EXIF trouvées.
    pub has_exif: bool,
    /// Tous les champs EXIF bruts (pas pour les photos RAW dont seuls les principaux sont lus).
    pub all_exif: Vec<(String, String)>,
}

impl Properties {
    pub fn read(path: &Path, image: Option<&DecodedImage>) -> Self {
        let mut summary = Vec::new();
        let mut push = |k: String, v: String| summary.push((k, v));

        push(
            tr!("Nom", "Name"),
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        );
        push(
            tr!("Dossier", "Folder"),
            path.parent().map(|p| p.display().to_string()).unwrap_or_default(),
        );
        if let Ok(meta) = std::fs::metadata(path) {
            push(tr!("Taille", "Size"), human_size(meta.len()));
            if let Ok(modified) = meta.modified() {
                push(tr!("Modifié le", "Modified"), format_time(modified));
            }
        }
        if let Some(img) = image {
            let [w, h] = img.original_size;
            let megapixels = format_decimal((w as f64 * h as f64) / 1e6);
            push(
                tr!("Dimensions", "Dimensions"),
                tr!("{w} × {h} ({megapixels} Mpx)", "{w} × {h} ({megapixels} MP)"),
            );
            push(
                tr!("Profil couleur", "Color profile"),
                img.color_profile
                    .clone()
                    .unwrap_or_else(|| tr!("aucun (sRGB supposé)", "none (sRGB assumed)")),
            );
        }

        let mut all_exif = Vec::new();
        let exif = File::open(path)
            .ok()
            .and_then(|f| exif::Reader::new().read_from_container(&mut BufReader::new(f)).ok());
        // Photos RAW que ce lecteur ne connaît pas (CR3, RAF, RW2…) : les principaux champs, lus
        // par le décodeur RAW.
        let shot = match &exif {
            Some(exif) => Some(Shot::from_exif(exif)),
            None if is_raw(path) => Shot::from_raw(path),
            None => None,
        };
        let has_exif = shot.is_some();
        let shot = shot.unwrap_or_default();
        let camera = match (shot.make, shot.model) {
            (Some(make), Some(model)) if model.starts_with(&make) => Some(model),
            (Some(make), Some(model)) => Some(format!("{make} {model}")),
            (a, b) => a.or(b),
        };
        let focal = match (shot.focal, shot.focal_35mm) {
            (Some(f), Some(eq)) => Some(tr!("{f} (éq. 24×36 : {eq})", "{f} (35 mm equiv.: {eq})")),
            (a, b) => a.or(b),
        };
        let fields = [
            (tr!("Prise de vue", "Taken"), shot.taken),
            (tr!("Appareil", "Camera"), camera),
            (tr!("Objectif", "Lens"), shot.lens),
            (tr!("Exposition", "Exposure"), shot.exposure),
            (tr!("Ouverture", "Aperture"), shot.aperture),
            ("ISO".to_owned(), shot.iso),
            (tr!("Focale", "Focal length"), focal),
            ("Flash".to_owned(), shot.flash),
            (tr!("Logiciel", "Software"), shot.software),
            ("Altitude".to_owned(), shot.altitude),
            (
                tr!("Position GPS", "GPS location"),
                shot.gps.map(|(lat, lon)| format!("{lat:.6}, {lon:.6}")),
            ),
        ];
        for (label, value) in fields {
            if let Some(v) = value {
                push(label, v);
            }
        }

        if let Some(exif) = &exif {
            for f in exif.fields() {
                if f.tag == Tag::MakerNote {
                    continue;
                }
                let mut value = f.display_value().with_unit(exif).to_string();
                if value.len() > 200 {
                    value.truncate(value.floor_char_boundary(200));
                    value.push('…');
                }
                all_exif.push((format!("{} ({})", f.tag, f.ifd_num), value));
            }
        }

        Self {
            summary,
            gps: shot.gps,
            has_exif,
            all_exif,
        }
    }
}

/// Principaux champs de la prise de vue, déjà mis en forme.
#[derive(Default)]
struct Shot {
    taken: Option<String>,
    make: Option<String>,
    model: Option<String>,
    lens: Option<String>,
    exposure: Option<String>,
    aperture: Option<String>,
    iso: Option<String>,
    focal: Option<String>,
    focal_35mm: Option<String>,
    flash: Option<String>,
    software: Option<String>,
    altitude: Option<String>,
    gps: Option<(f64, f64)>,
}

impl Shot {
    fn from_exif(exif: &exif::Exif) -> Self {
        let get = |tag: Tag| {
            let field = exif.get_field(tag, In::PRIMARY)?;
            Some(match &field.value {
                // Texte en plusieurs morceaux, parfois complétés de morceaux vides : les morceaux
                // non vides, sans guillemets.
                Value::Ascii(parts) if parts.len() > 1 => parts
                    .iter()
                    .map(|p| String::from_utf8_lossy(p).trim().to_owned())
                    .filter(|p| !p.is_empty())
                    .collect::<Vec<_>>()
                    .join(", "),
                _ => field
                    .display_value()
                    .with_unit(exif)
                    .to_string()
                    .trim_matches('"')
                    .to_owned(),
            })
            .filter(|v| !v.is_empty())
        };
        Self {
            taken: get(Tag::DateTimeOriginal),
            make: get(Tag::Make),
            model: get(Tag::Model),
            lens: get(Tag::LensModel),
            exposure: get(Tag::ExposureTime),
            aperture: get(Tag::FNumber),
            iso: get(Tag::PhotographicSensitivity),
            focal: get(Tag::FocalLength),
            focal_35mm: get(Tag::FocalLengthIn35mmFilm),
            flash: get(Tag::Flash),
            software: get(Tag::Software),
            altitude: get(Tag::GPSAltitude),
            gps: gps_coordinates(exif),
        }
    }

    /// Mêmes champs, présentés comme ci-dessus (`1/250 s`, `f/2.8`, `50 mm`…).
    fn from_raw(path: &Path) -> Option<Self> {
        let source = rawler::rawsource::RawSource::new(path).ok()?;
        let decoder = rawler::get_decoder(&source).ok()?;
        let metadata = decoder.raw_metadata(&source, &Default::default()).ok()?;
        let exif = &metadata.exif;
        let ratio = |n: u32, d: u32| (n > 0 && d > 0).then(|| n as f64 / d as f64);
        let number = |v: f64| {
            let text = format!("{v:.1}");
            text.strip_suffix(".0").map(str::to_owned).unwrap_or(text)
        };
        let gps = exif.gps.as_ref().and_then(|gps| {
            let coord = |value: &Option<[_; 3]>, reference: &Option<String>, negative: &str| {
                let [d, m, s]: [(u32, u32); 3] = value.as_ref()?.map(|r: rawler::formats::tiff::Rational| (r.n, r.d));
                let deg =
                    ratio(d.0, d.1)? + ratio(m.0, m.1).unwrap_or(0.0) / 60.0 + ratio(s.0, s.1).unwrap_or(0.0) / 3600.0;
                Some(if reference.as_deref() == Some(negative) {
                    -deg
                } else {
                    deg
                })
            };
            Some((
                coord(&gps.gps_latitude, &gps.gps_latitude_ref, "S")?,
                coord(&gps.gps_longitude, &gps.gps_longitude_ref, "W")?,
            ))
        });
        Some(Self {
            // « 2024:05:01 12:00:00 » : date à la manière de l'autre lecteur.
            taken: exif.date_time_original.as_ref().map(|d| d.replacen(':', "-", 2)),
            make: Some(metadata.make.clone()).filter(|m| !m.is_empty()),
            model: Some(metadata.model.clone()).filter(|m| !m.is_empty()),
            lens: exif
                .lens_model
                .clone()
                .or_else(|| metadata.lens.as_ref().map(|l| l.lens_model.clone())),
            exposure: exif.exposure_time.and_then(|r| {
                let seconds = ratio(r.n, r.d)?;
                Some(if seconds < 1.0 {
                    format!("1/{} s", (1.0 / seconds).round())
                } else {
                    format!("{} s", number(seconds))
                })
            }),
            aperture: exif
                .fnumber
                .and_then(|r| Some(format!("f/{}", number(ratio(r.n, r.d)?)))),
            iso: exif
                .iso_speed_ratings
                .map(u32::from)
                .or(exif.iso_speed)
                .map(|iso| iso.to_string()),
            focal: exif
                .focal_length
                .and_then(|r| Some(format!("{} mm", number(ratio(r.n, r.d)?)))),
            focal_35mm: None,
            flash: None,
            software: None,
            altitude: exif
                .gps
                .as_ref()
                .and_then(|g| g.gps_altitude)
                .and_then(|r| Some(format!("{} m", number(ratio(r.n, r.d)?)))),
            gps,
        })
    }
}

fn gps_coordinates(exif: &exif::Exif) -> Option<(f64, f64)> {
    let coord = |tag: Tag, ref_tag: Tag, negative: u8| {
        let Value::Rational(v) = &exif.get_field(tag, In::PRIMARY)?.value else {
            return None;
        };
        let deg = v.first()?.to_f64()
            + v.get(1).map_or(0.0, |m| m.to_f64() / 60.0)
            + v.get(2).map_or(0.0, |s| s.to_f64() / 3600.0);
        let is_negative = match &exif.get_field(ref_tag, In::PRIMARY)?.value {
            Value::Ascii(a) => a.first().and_then(|s| s.first()) == Some(&negative),
            _ => false,
        };
        Some(if is_negative { -deg } else { deg })
    };
    Some((
        coord(Tag::GPSLatitude, Tag::GPSLatitudeRef, b'S')?,
        coord(Tag::GPSLongitude, Tag::GPSLongitudeRef, b'W')?,
    ))
}

fn human_size(bytes: u64) -> String {
    let b = bytes as f64;
    if bytes < 1024 {
        return tr!("{bytes} octets", "{bytes} bytes");
    }
    let s = if b >= 1024.0 * 1024.0 {
        let size = format_decimal(b / 1024.0 / 1024.0);
        tr!("{size} Mo", "{size} MB")
    } else {
        let size = (b / 1024.0).round();
        tr!("{size} Ko", "{size} KB")
    };
    tr!("{s} ({bytes} octets)", "{s} ({bytes} bytes)")
}

/// Un chiffre après la virgule, avec le séparateur décimal de la langue.
fn format_decimal(value: f64) -> String {
    let text = format!("{value:.1}");
    if crate::i18n::french() {
        text.replace('.', ",")
    } else {
        text
    }
}

fn format_time(time: std::time::SystemTime) -> String {
    let format = if crate::i18n::french() {
        "%d/%m/%Y %H:%M:%S"
    } else {
        "%m/%d/%Y %-I:%M:%S %p"
    };
    // Heure dans le fuseau horaire du système.
    jiff::ZonedDateTime::try_from(time)
        .map(|t| t.strftime(format).to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(human_size(500), "500 octets");
        assert_eq!(human_size(2_500_000), "2,4 Mo (2500000 octets)");
    }
}
