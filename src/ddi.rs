//! Developer disk image install (device-protocol.md §7): cryptexd from
//! Xcode's copy or a pinned public copy, else the image mounter.

use std::path::{Path, PathBuf};
use std::time::Duration;

use idevice::ReadWrite;
use idevice::cryptexd::{Cryptex1Assets, CryptexInstallRequest, CryptexdClient};
use idevice::provider::IdeviceProvider;
use idevice::rsd::RsdHandshake;
use idevice::tcp::handle::AdapterHandle;
use sha2::{Digest, Sha256};

/// The pinned commit of the public image repository.
pub const COMMIT: &str = "a1020f81b6429f5ce40408cbe21c690512b613b5";
const REPO: &str = "doronz88/DeveloperDiskImage";
const FOLDER: &str = "PersonalizedImages/Xcode_iOS_DDI_Cryptex";

/// The fetched files and their SHA-256.
pub const FILES: &[(&str, &str)] = &[
    ("BuildManifest.plist", "537391eb2f37e604fc693f422c1568af97220067853e663391ba3e8258569d6e"),
    ("Image.dmg", "500d4139f7963650e6c796d950267ed38909e7d183ad26bba073257529bfe173"),
    ("Image.dmg.cryptex_info", "0180ee20ce5daa7978fe38f24c742361726789ea6af82c3c1d2afc480734a531"),
    ("Image.dmg.root_hash", "5f3281961396be5fe008e11641ffc25c7db24c11d3789ff0c4ff0fa6d47b94ca"),
    ("Image.dmg.trustcache", "2719aa3f1c99245432512116fb8a56d55ec224c706e545772d4c17c1233ac475"),
];

pub const XCODE: &str = "Xcode";
pub const REPOSITORY: &str = "DeveloperDiskImage repository";
pub const ALREADY: &str = "already installed";

const INSTALL_LIMIT: Duration = Duration::from_secs(300);
const MOUNTER_LIMIT: Duration = Duration::from_secs(180);

type Boxed<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// `<state dir>/ddi/<first 12 of the commit>`.
pub fn cache_dir() -> PathBuf {
    crate::paths::state_dir().join("ddi").join(&COMMIT[..12])
}

/// Xcode's image folder, if this computer has one.
pub fn xcode_dir() -> Option<PathBuf> {
    let candidates = [
        PathBuf::from("/Library/Developer/DeveloperDiskImages/iOS_DDI/Restore"),
        crate::paths::home().join("Library/Developer/DeveloperDiskImages/iOS_DDI/Restore"),
    ];
    candidates.into_iter().find(|d| d.join("BuildManifest.plist").is_file())
}

fn url(file: &str) -> String {
    format!("https://raw.githubusercontent.com/{REPO}/{COMMIT}/{FOLDER}/{file}")
}

/// SHA-256 of a file, lower-case hex.
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    let mut f = std::fs::File::open(path)?;
    std::io::copy(&mut f, &mut hasher)?;
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Check a downloaded `.part` file; on a mismatch it is deleted.
pub fn accept_part(part: &Path, target: &Path, name: &str, want: &str) -> Result<(), String> {
    let got = sha256_file(part).map_err(|e| format!("{name}: {e}"))?;
    if got != want {
        let _ = std::fs::remove_file(part);
        return Err(format!("{name}: checksum {got} does not match {want}"));
    }
    match std::fs::rename(part, target) {
        Ok(()) => Ok(()),
        // Another daemon may have published the same verified file first (Windows refuses to replace a file that
        // is open); a target that already has the right hash is as good as our own.
        Err(_) if sha256_file(target).ok().as_deref() == Some(want) => {
            let _ = std::fs::remove_file(part);
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(part);
            Err(format!("{name}: {e}"))
        }
    }
}

/// A working-file path of its own for one download, so daemons of several phones fetching at once never share one.
fn part_path(dir: &Path, name: &str) -> std::path::PathBuf {
    let nanos =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    dir.join(format!("{name}.{}-{nanos}.part", std::process::id()))
}

/// Download the pinned image into `dir` (files already right are kept).
pub async fn fetch_into(dir: &Path) -> Result<(), String> {
    crate::paths::private_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for (name, want) in FILES {
        let target = dir.join(name);
        let good = {
            let t = target.clone();
            tokio::task::spawn_blocking(move || sha256_file(&t).ok()).await.ok().flatten()
        };
        if good.as_deref() == Some(*want) {
            continue;
        }
        let part = part_path(dir, name);
        let status = tokio::process::Command::new("curl")
            .args(["--fail", "--silent", "--show-error", "--location", "--retry", "2", "--output"])
            .arg(&part)
            .arg(url(name))
            .stdin(std::process::Stdio::null())
            .status()
            .await
            .map_err(|e| format!("download {name} failed ({e})"))?;
        if !status.success() {
            let _ = std::fs::remove_file(&part);
            return Err(format!("download {name} failed ({status})"));
        }
        let (p, t, n, w) = (part.clone(), target.clone(), name.to_string(), want.to_string());
        tokio::task::spawn_blocking(move || accept_part(&p, &t, &n, &w))
            .await
            .map_err(|e| format!("{name}: {e}"))??;
    }
    Ok(())
}

const CRYPTEXD: &str = "com.apple.security.cryptexd.remote";
const DDI_CRYPTEX: &str = "com.apple.MobileAsset.DDI";

type Cryptexd = CryptexdClient<Box<dyn ReadWrite + 'static>>;

/// A new cryptexd connection (it serves one routine per connection).
async fn cryptexd(rsd: &mut AdapterHandle, handshake: &RsdHandshake) -> Result<Cryptexd, String> {
    let port = handshake.services.get(CRYPTEXD).map(|s| s.port).ok_or(format!("{CRYPTEXD} is not on offer"))?;
    let stream: Box<dyn ReadWrite + 'static> = Box::new(rsd.connect(port).await.map_err(|e| e.to_string())?);
    CryptexdClient::new(stream).await.map_err(|e| e.to_string())
}

/// Whether cryptexd lists the developer disk image.
async fn installed(rsd: &mut AdapterHandle, handshake: &RsdHandshake) -> Result<bool, String> {
    let list = cryptexd(rsd, handshake).await?.copy_installed().await.map_err(|e| e.to_string())?;
    Ok(list.iter().any(|c| c.identifier == DDI_CRYPTEX))
}

/// Personalize the assets with Apple's signing server and install them.
async fn install_assets(
    rsd: &mut AdapterHandle,
    handshake: &RsdHandshake,
    assets: &Cryptex1Assets,
) -> Result<(), String> {
    let chip = cryptexd(rsd, handshake).await?.read_personalization_identifiers().await.map_err(|e| e.to_string())?;
    let domain = assets.nonce_domain().map_err(|e| e.to_string())?;
    let nonce = cryptexd(rsd, handshake).await?.cryptex_nonce(domain).await.map_err(|e| e.to_string())?;
    let mut request = idevice::tss::TSSRequest::new();
    request.add_cryptex1_tags(&assets.build_identity, &chip, &nonce).map_err(|e| e.to_string())?;
    let answer = request.send().await.map_err(|e| e.to_string())?;
    let answer = answer.into_dictionary().ok_or("the signing server's answer is not a dictionary")?;
    let im4m = answer
        .get("Cryptex1,Ticket")
        .or_else(|| answer.get("ApImg4Ticket"))
        .and_then(plist::Value::as_data)
        .ok_or("the signing server sent no ticket")?
        .to_vec();
    let props = assets.cryptex1_properties().map_err(|e| e.to_string())?;
    let req = CryptexInstallRequest::new(
        assets.image.clone(),
        assets.trustcache.clone(),
        im4m,
        assets.info.clone(),
        assets.volumehash.clone(),
        props,
    );
    cryptexd(rsd, handshake).await?.install(req).await.map_err(|e| e.to_string())?;
    if installed(rsd, handshake).await? { Ok(()) } else { Err("the image is not listed after the install".into()) }
}

/// Install through cryptexd from each source in order; the first success's label.
async fn cryptex(rsd: &mut AdapterHandle, handshake: &RsdHandshake) -> Result<String, String> {
    let mut errors = Vec::new();
    let mut sources: Vec<(&str, PathBuf)> = Vec::new();
    if let Some(dir) = xcode_dir() {
        sources.push((XCODE, dir));
    }
    let dir = cache_dir();
    match fetch_into(&dir).await {
        Ok(()) => sources.push((REPOSITORY, dir)),
        Err(e) => errors.push(format!("fetch: {e}")),
    }
    for (label, dir) in sources {
        let attempt = async {
            let assets = Cryptex1Assets::load(&dir).await.map_err(|e| e.to_string())?;
            install_assets(rsd, handshake, &assets).await
        };
        match attempt.await {
            Ok(_) => return Ok(label.to_string()),
            Err(e) => errors.push(format!("{label}: {e}")),
        }
    }
    Err(errors.join("; "))
}

fn as_number(v: &plist::Value) -> Option<u64> {
    if let Some(s) = v.as_string() {
        let s = s.trim();
        return match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
            Some(hex) => u64::from_str_radix(hex, 16).ok(),
            None => s.parse().ok(),
        };
    }
    v.as_unsigned_integer().or_else(|| v.as_signed_integer().map(|i| i as u64))
}

/// The build identity for this board and chip, with its image and trust
/// cache paths.
pub fn pick_identity(manifest: &plist::Dictionary, board: u64, chip: u64) -> Result<(String, String), String> {
    let none = || "no Xcode developer disk image on this computer matches this phone model".to_string();
    let identities = manifest.get("BuildIdentities").and_then(plist::Value::as_array).ok_or_else(none)?;
    let identity = identities
        .iter()
        .filter_map(plist::Value::as_dictionary)
        .find(|i| {
            i.get("ApBoardID").and_then(as_number) == Some(board) && i.get("ApChipID").and_then(as_number) == Some(chip)
        })
        .ok_or_else(none)?;
    let path = |component: &str| {
        identity
            .get("Manifest")
            .and_then(plist::Value::as_dictionary)
            .and_then(|m| m.get(component))
            .and_then(plist::Value::as_dictionary)
            .and_then(|c| c.get("Info"))
            .and_then(plist::Value::as_dictionary)
            .and_then(|i| i.get("Path"))
            .and_then(plist::Value::as_string)
            .map(str::to_string)
            .ok_or_else(|| format!("the matching image has no {component} path"))
    };
    Ok((path("PersonalizedDMG")?, path("LoadableTrustCache")?))
}

/// The image-mounter route for phones before iOS 17.4 (Xcode's copy only).
async fn mounter(provider: &dyn IdeviceProvider) -> Result<(), String> {
    use idevice::IdeviceService;
    use idevice::lockdown::LockdownClient;
    use idevice::mobile_image_mounter::ImageMounter;
    let dir = xcode_dir().ok_or("no Xcode developer disk image on this computer")?;
    let manifest_bytes = tokio::fs::read(dir.join("BuildManifest.plist")).await.map_err(|e| e.to_string())?;
    let manifest: plist::Dictionary = plist::from_bytes(&manifest_bytes).map_err(|e| e.to_string())?;
    let mut lockdown = LockdownClient::connect(provider).await.map_err(|e| e.to_string())?;
    let pairing = provider.get_pairing_file().await.map_err(|e| e.to_string())?;
    lockdown.start_session(&pairing).await.map_err(|e| e.to_string())?;
    let mut value = async |key: &str| lockdown.get_value(Some(key), None).await.ok().as_ref().and_then(as_number);
    let board = value("BoardId").await;
    let chip = value("ChipID").await;
    let ecid = value("UniqueChipID").await.ok_or("the phone did not report its chip id")?;
    let (image, trust) = pick_identity(&manifest, board.unwrap_or(u64::MAX), chip.unwrap_or(u64::MAX))?;
    let image = tokio::fs::read(dir.join(image)).await.map_err(|e| e.to_string())?;
    let trust = tokio::fs::read(dir.join(trust)).await.map_err(|e| e.to_string())?;
    let mut im = ImageMounter::connect(provider).await.map_err(|e| e.to_string())?;
    im.mount_personalized(provider, image, trust, &manifest_bytes, None, ecid).await.map_err(|e| e.to_string())
}

/// Install the image when cryptexd has none. The source's label
/// (`already installed`, `Xcode`, `DeveloperDiskImage repository`), or
/// `cryptex install failed: …; image mounter: …`.
pub fn install<'a>(
    rsd: &'a mut AdapterHandle,
    handshake: &'a RsdHandshake,
    provider: &'a dyn IdeviceProvider,
) -> Boxed<'a, Result<String, String>> {
    Box::pin(async move {
        if let Ok(true) = installed(rsd, handshake).await {
            return Ok(ALREADY.to_string());
        }
        let cryptex_error = match tokio::time::timeout(INSTALL_LIMIT, cryptex(rsd, handshake)).await {
            Ok(Ok(label)) => return Ok(label),
            Ok(Err(e)) => e,
            Err(_) => "timed out after 300 s".to_string(),
        };
        match tokio::time::timeout(MOUNTER_LIMIT, mounter(provider)).await {
            Ok(Ok(())) => Ok(XCODE.to_string()),
            Ok(Err(e)) => Err(format!("cryptex install failed: {cryptex_error}; image mounter: {e}")),
            Err(_) => Err(format!("cryptex install failed: {cryptex_error}; image mounter: timed out after 180 s")),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use plist::Value;

    fn identity(board: Value, chip: Value, dmg: &str) -> Value {
        let info = |p: &str| {
            let mut i = plist::Dictionary::new();
            i.insert("Path".into(), p.into());
            let mut c = plist::Dictionary::new();
            c.insert("Info".into(), Value::Dictionary(i));
            Value::Dictionary(c)
        };
        let mut m = plist::Dictionary::new();
        m.insert("PersonalizedDMG".into(), info(dmg));
        m.insert("LoadableTrustCache".into(), info("tc"));
        let mut d = plist::Dictionary::new();
        d.insert("ApBoardID".into(), board);
        d.insert("ApChipID".into(), chip);
        d.insert("Manifest".into(), Value::Dictionary(m));
        Value::Dictionary(d)
    }

    #[test]
    fn the_identity_matches_board_and_chip() {
        let mut manifest = plist::Dictionary::new();
        manifest.insert(
            "BuildIdentities".into(),
            Value::Array(vec![
                identity("0x0C".into(), "0x8120".into(), "a.dmg"),
                identity(Value::Integer(14.into()), Value::Integer(0x8130.into()), "b.dmg"),
            ]),
        );
        assert_eq!(pick_identity(&manifest, 12, 0x8120).unwrap(), ("a.dmg".into(), "tc".into()));
        assert_eq!(pick_identity(&manifest, 14, 0x8130).unwrap().0, "b.dmg");
        assert_eq!(
            pick_identity(&manifest, 1, 2).unwrap_err(),
            "no Xcode developer disk image on this computer matches this phone model"
        );
    }

    #[test]
    fn two_downloads_of_one_file_never_share_a_working_file() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (part_path(dir.path(), "Image.dmg"), part_path(dir.path(), "Image.dmg"));
        assert_ne!(a, b);
        let want = {
            std::fs::write(&a, b"same bytes").unwrap();
            sha256_file(&a).unwrap()
        };
        std::fs::write(&b, b"same bytes").unwrap();
        let target = dir.path().join("Image.dmg");
        accept_part(&a, &target, "Image.dmg", &want).unwrap();
        accept_part(&b, &target, "Image.dmg", &want).unwrap();
        assert_eq!(sha256_file(&target).unwrap(), want);
        assert!(!a.exists() && !b.exists());
    }

    #[test]
    fn a_wrong_checksum_deletes_the_part() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("Image.dmg.part");
        std::fs::write(&part, b"not the image").unwrap();
        let e = accept_part(&part, &dir.path().join("Image.dmg"), "Image.dmg", FILES[1].1).unwrap_err();
        assert!(e.starts_with("Image.dmg: checksum ") && e.ends_with(&format!("does not match {}", FILES[1].1)), "{e}");
        assert!(!part.exists());
        let want = sha256_file(&{
            std::fs::write(&part, b"abc").unwrap();
            part.clone()
        })
        .unwrap();
        assert_eq!(want, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        accept_part(&part, &dir.path().join("x"), "x", &want).unwrap();
        assert!(dir.path().join("x").exists());
        assert_eq!(cache_dir().file_name().unwrap(), "a1020f81b642");
    }

    // device-protocol.md acceptance 25 (network, opt-in).
    #[tokio::test]
    #[ignore = "network: downloads about 18 MB from GitHub"]
    async fn device_protocol_t25_fetch_the_pinned_image() {
        let dir = tempfile::tempdir().unwrap();
        fetch_into(dir.path()).await.unwrap();
        for (name, want) in FILES {
            assert_eq!(sha256_file(&dir.path().join(name)).unwrap(), *want);
        }
        assert!(std::fs::metadata(dir.path().join("Image.dmg")).unwrap().len() > 1_000_000);
        Cryptex1Assets::load(dir.path()).await.unwrap();
        let before = std::fs::metadata(dir.path().join("Image.dmg")).unwrap().modified().unwrap();
        fetch_into(dir.path()).await.unwrap();
        assert_eq!(std::fs::metadata(dir.path().join("Image.dmg")).unwrap().modified().unwrap(), before);
    }
}
