//! Players' heads for the Servers page: the face of the skin the game shows for them. Without the skin
//! service a player has vanilla's default skin for their UUID (`DefaultPlayerSkin.get`), read from the
//! player's own prepared game files.
use std::path::Path;

/// `DefaultPlayerSkin.get(UUID)`: the default skin by `UUID.hashCode` (as the game's tab list picks it).
pub fn default_skin(uuid: u128) -> &'static str {
    const SKINS: [&str; 18] = [
        "slim/alex",
        "slim/ari",
        "slim/efe",
        "slim/kai",
        "slim/makena",
        "slim/noor",
        "slim/steve",
        "slim/sunny",
        "slim/zuri",
        "wide/alex",
        "wide/ari",
        "wide/efe",
        "wide/kai",
        "wide/makena",
        "wide/noor",
        "wide/steve",
        "wide/sunny",
        "wide/zuri",
    ];
    let hilo = ((uuid >> 64) as u64) ^ (uuid as u64);
    let hash = ((hilo >> 32) as i32) ^ (hilo as i32);
    SKINS[hash.rem_euclid(SKINS.len() as i32) as usize]
}

/// A UUID written with or without dashes.
pub fn parse_uuid(text: &str) -> Option<u128> {
    let hex: String = text.chars().filter(|c| *c != '-').collect();
    (hex.len() == 32).then(|| u128::from_str_radix(&hex, 16).ok())?
}

/// The 8 by 8 face, row by row as RGBA, with the hat layer over it: what the tab list draws.
pub fn face(skin_png: &[u8]) -> Option<Vec<[u8; 4]>> {
    let skin = image::load_from_memory_with_format(skin_png, image::ImageFormat::Png)
        .ok()?
        .to_rgba8();
    if skin.width() < 64 || skin.height() < 32 {
        return None;
    }
    let mut out = Vec::with_capacity(64);
    for y in 0..8 {
        for x in 0..8 {
            let base = skin.get_pixel(8 + x, 8 + y).0;
            let hat = skin.get_pixel(40 + x, 8 + y).0;
            out.push(if hat[3] > 0 { hat } else { base });
        }
    }
    Some(out)
}

/// The default skin a player with `uuid` wears, as a file of the prepared game files in
/// `resources`, and whether its arms are slim.
pub fn default_skin_file(resources: &Path, uuid: &str) -> Option<(std::path::PathBuf, bool)> {
    let skin = default_skin(parse_uuid(uuid)?);
    let path = resources
        .join("assets/minecraft/textures/entity/player")
        .join(format!("{skin}.png"));
    Some((path, skin.starts_with("slim/")))
}

/// The face of a player with a default skin, from the prepared game files in `resources`.
pub fn default_face(resources: &Path, uuid: &str) -> Option<Vec<[u8; 4]>> {
    face(&std::fs::read(default_skin_file(resources, uuid)?.0).ok()?)
}

fn profile_pixels(png: &[u8]) -> Option<Vec<[u8; 4]>> {
    // Check dimensions before decoding a downloaded image; skin heads need no large allocation.
    let dimensions =
        image::ImageReader::with_format(std::io::Cursor::new(png), image::ImageFormat::Png)
            .into_dimensions()
            .ok()?;
    matches!(dimensions, (64, 32 | 64))
        .then(|| face(png))
        .flatten()
}

/// The whole skin PNG `profile_face` kept for `url` in `cache`, if it fetched it.
pub fn cached_skin(url: &str, cache: &Path) -> Option<Vec<u8>> {
    use sha1::{Digest, Sha1};
    std::fs::read(cache.join(format!("{:x}.png", Sha1::digest(url.as_bytes())))).ok()
}

/// A signed-in profile's public skin, cached independently of its authentication tokens.
/// This may do disk/network I/O and must run on a worker. Missing skins use the UUID default;
/// the `bool` says the download failed, so the real skin is worth asking for again later.
pub fn profile_face(
    account: &crate::account::Account,
    cache: &Path,
    resources: &Path,
) -> (Option<Vec<[u8; 4]>>, bool) {
    let failed = std::cell::Cell::new(false);
    let face = profile_face_with(account, cache, resources, &|url| {
        use std::io::Read;
        failed.set(true);
        let response = crate::proxy::agent(
            ureq::AgentBuilder::new().timeout(std::time::Duration::from_secs(10)),
            url,
        )
        .build()
        .get(url)
        .call()
        .ok()?;
        let mut bytes = Vec::new();
        response
            .into_reader()
            .take(1024 * 1024)
            .read_to_end(&mut bytes)
            .ok()?;
        failed.set(false);
        Some(bytes)
    });
    (face, failed.get())
}

/// How long a skin URL Ely.by's skin system gave is trusted before it is asked again (a skin
/// changed on ely.by shows within a day).
const SKIN_URL_FOR: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// The skin URL Ely.by's skin system lists for the player `name`, kept beside the cached skins for
/// [`SKIN_URL_FOR`]. None when it has none (the default skin) or can't be reached.
fn ely_skin(name: &str, cache: &Path, fetch: &dyn Fn(&str) -> Option<Vec<u8>>) -> Option<String> {
    let key: String = name.bytes().map(|b| format!("{b:02x}")).collect();
    let file = cache.join(format!("ely-{key}.skin-url"));
    // A player with no skin is asked again soon: one added on ely.by shows within minutes.
    let meta = std::fs::metadata(&file).ok();
    let ttl = match meta.as_ref().map(std::fs::Metadata::len) {
        Some(0) => std::time::Duration::from_secs(300),
        _ => SKIN_URL_FOR,
    };
    let fresh = meta
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < ttl);
    if fresh {
        if let Ok(url) = std::fs::read_to_string(&file) {
            return (!url.is_empty()).then_some(url);
        }
    }
    let body = fetch(&crate::account::elyby::textures_url(
        &crate::account::elyby::skins_base(),
        name,
    ))?;
    // An empty answer (204): the player has no skin and wears the default one; remembered too.
    let url = if body.is_empty() {
        String::new()
    } else {
        let textures: serde_json::Value = serde_json::from_slice(&body).ok()?;
        textures["SKIN"]["url"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    if std::fs::create_dir_all(cache).is_ok() {
        let _ = std::fs::write(&file, &url);
    }
    (!url.is_empty()).then_some(url)
}

/// The skin hosts the launcher fetches from: Minecraft's textures (the skin system proxies
/// Mojang's) and Ely.by's own storage. Never send credentials to a skin host.
fn skin_host_ok(url: &str) -> bool {
    const MINECRAFT: [&str; 2] = [
        "https://textures.minecraft.net/texture/",
        "http://textures.minecraft.net/texture/",
    ];
    MINECRAFT
        .iter()
        .chain(&horizon_addresses::ELY_SKIN_FILES)
        .find_map(|host| url.strip_prefix(host))
        .map(|file| file.strip_suffix(".png").unwrap_or(file))
        .is_some_and(|hash| !hash.is_empty() && hash.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn profile_face_with(
    account: &crate::account::Account,
    cache: &Path,
    resources: &Path,
    fetch: &dyn Fn(&str) -> Option<Vec<u8>>,
) -> Option<Vec<[u8; 4]>> {
    use sha1::{Digest, Sha1};
    // An account saved without its skin (signed in before skins were kept, or the skin system
    // didn't answer then) asks the skin system, which needs no token.
    let url = account
        .skin
        .as_ref()
        .map(|(url, _)| url.clone())
        .or_else(|| ely_skin(&account.name, cache, fetch));
    if let Some(url) = url.filter(|url| skin_host_ok(url)) {
        let file = cache.join(format!("{:x}.png", Sha1::digest(url.as_bytes())));
        if let Some(face) = std::fs::read(&file)
            .ok()
            .and_then(|png| profile_pixels(&png))
        {
            return Some(face);
        }
        if let Some(png) = fetch(&url) {
            if let Some(face) = profile_pixels(&png) {
                if std::fs::create_dir_all(cache).is_ok() {
                    let _ = std::fs::write(file, png);
                }
                return Some(face);
            }
        }
    }
    default_face(resources, &account.uuid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_skins_follow_the_uuid_hash() {
        // OfflinePlayer:Alex and OfflinePlayer:Steve, as vanilla's server makes them.
        assert_eq!(
            parse_uuid("36532b5e-c442-3dbb-a24c-c7e55d0f979a"),
            Some(0x36532b5ec4423dbba24cc7e55d0f979a)
        );
        assert_eq!(default_skin(0), "slim/alex");
        assert_eq!(default_skin(1), "slim/ari");
        assert_eq!(default_skin(u128::MAX), "slim/alex");
        assert!(parse_uuid("not-a-uuid").is_none());
    }

    #[test]
    fn the_face_wears_its_hat() {
        let mut skin = image::RgbaImage::new(64, 64);
        skin.put_pixel(8, 8, image::Rgba([1, 2, 3, 255]));
        skin.put_pixel(9, 8, image::Rgba([4, 5, 6, 255]));
        skin.put_pixel(41, 8, image::Rgba([7, 8, 9, 255]));
        let mut png = Vec::new();
        skin.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let face = face(&png).unwrap();
        assert_eq!(face.len(), 64);
        assert_eq!(face[0], [1, 2, 3, 255]);
        assert_eq!(face[1], [7, 8, 9, 255]);
    }

    #[test]
    fn profile_heads_are_cached_by_skin_and_work_offline() {
        let dir = std::env::temp_dir().join(format!(
            "hz-profile-head-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut skin = image::RgbaImage::new(64, 64);
        skin.put_pixel(8, 8, image::Rgba([12, 34, 56, 255]));
        let mut png = Vec::new();
        skin.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let mut account = crate::account::Account {
            name: "TestPlayer".into(),
            uuid: "00000000000000000000000000000000".into(),
            skin: Some((
                "https://textures.minecraft.net/texture/abc".into(),
                "classic".into(),
            )),
            cape: None,
        };
        let calls = std::cell::Cell::new(0);
        let fetch = |_: &str| {
            calls.set(calls.get() + 1);
            Some(png.clone())
        };
        let head = profile_face_with(&account, &dir, &dir, &fetch).unwrap();
        assert_eq!(head[0], [12, 34, 56, 255]);
        assert_eq!(
            profile_face_with(&account, &dir, &dir, &|_| panic!(
                "cached head must not need the network"
            )),
            Some(head)
        );
        account.skin.as_mut().unwrap().0 = "https://textures.minecraft.net/texture/def".into();
        assert!(profile_face_with(&account, &dir, &dir, &fetch).is_some());
        assert_eq!(calls.get(), 2, "skin changes must not reuse an old image");
        assert!(profile_pixels(&png).is_some());
        let mut oversized = Vec::new();
        image::RgbaImage::new(128, 64)
            .write_to(
                &mut std::io::Cursor::new(&mut oversized),
                image::ImageFormat::Png,
            )
            .unwrap();
        assert!(profile_pixels(&oversized).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_account_saved_without_its_skin_asks_ely_bys_skin_system() {
        let dir = std::env::temp_dir().join(format!(
            "hz-profile-ely-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut skin = image::RgbaImage::new(64, 64);
        skin.put_pixel(8, 8, image::Rgba([90, 80, 70, 255]));
        let mut png = Vec::new();
        skin.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let skin_url = "http://ely.by/storage/skins/69c6740d2993e5d6f6a7fc92420efc29.png";
        let answer = format!(r#"{{"SKIN":{{"url":"{skin_url}"}}}}"#);
        let asked = std::cell::RefCell::new(Vec::new());
        let fetch = |url: &str| {
            asked.borrow_mut().push(url.to_owned());
            if url.ends_with("/textures/ErickSkrauch") {
                Some(answer.clone().into_bytes())
            } else if url == skin_url {
                Some(png.clone())
            } else {
                None
            }
        };
        let account = crate::account::Account {
            name: "ErickSkrauch".into(),
            uuid: "ffc8fdc95824509e8a57c99b940fb996".into(),
            skin: None,
            cape: None,
        };
        // No default skins in `resources`: the face can only be the skin system's skin.
        let none = dir.join("no-resources");
        let head = profile_face_with(&account, &dir, &none, &fetch).unwrap();
        assert_eq!(head[0], [90, 80, 70, 255]);
        assert!(
            asked.borrow()[0].ends_with("/textures/ErickSkrauch"),
            "{:?}",
            asked.borrow()
        );
        // Asked once: the URL and the skin are kept.
        asked.borrow_mut().clear();
        assert_eq!(profile_face_with(&account, &dir, &none, &fetch), Some(head));
        assert!(asked.borrow().is_empty(), "{:?}", asked.borrow());
        // A player with no skin (an empty answer) is remembered as such: no second question.
        let plain = crate::account::Account {
            name: "Plain".into(),
            ..account.clone()
        };
        let empty = |url: &str| {
            asked.borrow_mut().push(url.to_owned());
            Some(Vec::new())
        };
        assert!(profile_face_with(&plain, &dir, &none, &empty).is_none());
        asked.borrow_mut().clear();
        assert!(profile_face_with(&plain, &dir, &none, &empty).is_none());
        assert!(asked.borrow().is_empty(), "{:?}", asked.borrow());
        // Offline, with nothing kept: no face, so the launcher draws its user icon.
        let fresh = dir.join("fresh");
        assert!(profile_face_with(&account, &fresh, &none, &|_| None).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unavailable_profile_skin_uses_the_uuid_default() {
        let dir = std::env::temp_dir().join(format!("hz-profile-default-{}", std::process::id()));
        let path = dir.join("assets/minecraft/textures/entity/player/slim/alex.png");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut skin = image::RgbaImage::new(64, 64);
        skin.put_pixel(8, 8, image::Rgba([3, 5, 7, 255]));
        skin.save(&path).unwrap();
        let account = crate::account::Account {
            name: "TestPlayer".into(),
            uuid: "00000000000000000000000000000000".into(),
            skin: Some((
                "https://textures.minecraft.net/texture/abc".into(),
                "classic".into(),
            )),
            cape: None,
        };
        let head = profile_face_with(&account, &dir.join("cache"), &dir, &|_| None).unwrap();
        assert_eq!(head[0], [3, 5, 7, 255]);
        let mut blocked = account;
        blocked.skin.as_mut().unwrap().0 = "https://example.com/not-a-minecraft-skin".into();
        assert!(
            profile_face_with(&blocked, &dir.join("cache"), &dir, &|_| panic!(
                "must not fetch an arbitrary profile URL"
            ))
            .is_some()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
