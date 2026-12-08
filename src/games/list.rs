use std::path::PathBuf;

use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, REG_VALUE_TYPE, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW,
    RegQueryValueExW,
};
use windows::core::{PCWSTR, PWSTR, w};

pub fn windows_games() -> Vec<String> {
    let mut found = Vec::new();
    unsafe {
        let mut root = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("System\\GameConfigStore\\Children"),
            None,
            KEY_READ,
            &mut root,
        )
        .is_err()
        {
            return found;
        }
        let mut index = 0;
        loop {
            let mut name = [0u16; 260];
            let mut length = name.len() as u32;
            if RegEnumKeyExW(
                root,
                index,
                Some(PWSTR(name.as_mut_ptr())),
                &mut length,
                None,
                None,
                None,
                None,
            )
            .is_err()
            {
                break;
            }
            index += 1;
            let mut child = HKEY::default();
            if RegOpenKeyExW(root, PCWSTR(name.as_ptr()), None, KEY_READ, &mut child).is_err() {
                continue;
            }
            let mut value = [0u16; 520];
            let mut bytes = (value.len() * 2) as u32;
            let mut kind = REG_VALUE_TYPE::default();
            if RegQueryValueExW(
                child,
                w!("MatchedExeFullPath"),
                None,
                Some(&mut kind),
                Some(value.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
            .is_ok()
            {
                let len = (bytes as usize / 2).min(value.len());
                let text = String::from_utf16_lossy(&value[..len]);
                let text = text.trim_end_matches('\0').to_lowercase();
                if !text.is_empty() && !found.contains(&text) {
                    found.push(text);
                }
            }
            let _ = RegCloseKey(child);
        }
        let _ = RegCloseKey(root);
    }
    found
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub x: f32,
    pub y: f32,
    pub scale: u32,
}

pub const MIN_SCALE: u32 = 75;
pub const MAX_SCALE: u32 = 200;

pub const DEFAULT_PLACE: Place = Place {
    x: 0.0,
    y: 0.0,
    scale: 100,
};

fn places_path() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(appdata).join("Moonlet").join("games.txt"))
}

pub fn load_places() -> Vec<(String, Place)> {
    let Some(path) = places_path() else {
        return Vec::new();
    };
    std::fs::read_to_string(path)
        .map(|text| parse_places(&text))
        .unwrap_or_default()
}

fn parse_places(text: &str) -> Vec<(String, Place)> {
    let mut places = Vec::new();
    for line in text.lines() {
        let mut parts = line.split('\t');
        if parts.next() != Some("pos") {
            continue;
        }
        let (Some(exe), Some(x), Some(y)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let (Ok(x), Ok(y)) = (x.parse::<f32>(), y.parse::<f32>()) else {
            continue;
        };
        if exe.is_empty() || !x.is_finite() || !y.is_finite() {
            continue;
        }
        let scale = parts
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(100)
            .clamp(MIN_SCALE, MAX_SCALE);
        places.retain(|(e, _): &(String, Place)| e != exe);
        places.push((
            exe.to_lowercase(),
            Place {
                x: x.clamp(0.0, 1.0),
                y: y.clamp(0.0, 1.0),
                scale,
            },
        ));
    }
    places
}

fn places_text(places: &[(String, Place)]) -> String {
    let mut text = String::new();
    for (exe, place) in places {
        text += &format!(
            "pos\t{exe}\t{}\t{}\t{}\n",
            thousandths(place.x),
            thousandths(place.y),
            place.scale
        );
    }
    text
}

fn thousandths(value: f32) -> String {
    let n = (value.clamp(0.0, 1.0) * 1000.0).round() as u32;
    if n == 1000 {
        "1".into()
    } else {
        format!("0.{n:03}")
    }
}

pub fn save_place(exe: &str, place: Place) {
    let Some(path) = places_path() else {
        return;
    };
    let mut places = load_places();
    places.retain(|(e, _)| e != exe);
    places.push((exe.to_string(), place));
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, places_text(&places)).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

pub fn place_of(places: &[(String, Place)], exe: &str) -> Place {
    places
        .iter()
        .find(|(e, _)| e == exe)
        .map_or(DEFAULT_PLACE, |(_, p)| *p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_round_trip() {
        let places = vec![
            (
                "robloxplayerbeta.exe".to_string(),
                Place {
                    x: 1.0,
                    y: 0.0,
                    scale: 150,
                },
            ),
            (
                "dota2.exe".to_string(),
                Place {
                    x: 0.25,
                    y: 0.5,
                    scale: 100,
                },
            ),
        ];
        assert_eq!(parse_places(&places_text(&places)), places);
    }

    #[test]
    fn bad_place_lines_are_skipped() {
        let text = "pos\ta.exe\t2\t-1\njunk\npos\tb.exe\tx\t0\npos\ta.exe\t0.5\t0.5\t900\n";
        let places = parse_places(text);
        let a = Place {
            x: 0.5,
            y: 0.5,
            scale: MAX_SCALE,
        };
        assert_eq!(places, vec![("a.exe".to_string(), a)]);
        assert_eq!(place_of(&places, "c.exe"), DEFAULT_PLACE);
    }
}
