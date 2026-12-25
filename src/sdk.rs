//! Downloads Google's Android Emulator, adb and an Android system image
//! straight from Google, without Java or Android Studio.

use anyhow::{Context, Result, anyhow, bail, ensure};
use roxmltree::{Document, Node};
use sha1::{Digest, Sha1};
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Duration;
use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

/// Android 11. Its image runs both 32-bit and 64-bit ARM games on a PC.
pub const API: u32 = 30;
pub const IMAGE_TAG: &str = "google_apis_playstore";

/// Room needed while installing: the downloads plus everything unpacked.
pub const INSTALL_BYTES: u64 = 12 << 30;

const REPOSITORY: &str = "https://dl.google.com/android/repository/";
const MAX_FAILURES: u32 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Emulator,
    PlatformTools,
    Image,
}

impl Part {
    pub const ALL: [Part; 3] = [Part::Emulator, Part::PlatformTools, Part::Image];

    fn id(self) -> String {
        match self {
            Part::Emulator => "emulator".into(),
            Part::PlatformTools => "platform-tools".into(),
            Part::Image => format!("system-images;android-{API};{IMAGE_TAG};x86_64"),
        }
    }

    /// Where the index and the files it lists live.
    fn location(self) -> (String, String) {
        match self {
            Part::Image => {
                let base = format!("{REPOSITORY}sys-img/{IMAGE_TAG}/");
                (format!("{base}sys-img2-3.xml"), base)
            }
            _ => (format!("{REPOSITORY}repository2-3.xml"), REPOSITORY.into()),
        }
    }

    /// Final folder. Its name matches the top folder inside the archive.
    pub fn folder(self, root: &Path) -> PathBuf {
        let sdk = root.join("sdk");
        match self {
            Part::Emulator => sdk.join("emulator"),
            Part::PlatformTools => sdk.join("platform-tools"),
            Part::Image => sdk.join(image_folder()),
        }
    }

    pub fn installed(self, root: &Path) -> bool {
        let folder = self.folder(root);
        match self {
            Part::Emulator => folder.join(program("emulator")).is_file(),
            Part::PlatformTools => folder.join(program("adb")).is_file(),
            Part::Image => folder.join("system.img").is_file(),
        }
    }
}

/// The system image's folder, relative to the SDK.
pub fn image_folder() -> PathBuf {
    ["system-images", &format!("android-{API}"), IMAGE_TAG, "x86_64"]
        .iter()
        .collect()
}

pub fn program(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

pub fn installed(root: &Path) -> bool {
    Part::ALL.iter().all(|part| part.installed(root))
}

#[derive(Clone, Debug)]
pub struct Package {
    pub part: Part,
    pub size: u64,
    sha1: String,
    url: String,
    license: String,
}

#[derive(Clone, Debug)]
pub struct License {
    pub id: String,
    pub text: String,
}

/// What Google currently offers, with the licenses that cover it.
#[derive(Clone, Debug)]
pub struct Catalog {
    pub packages: Vec<Package>,
    pub licenses: Vec<License>,
}

impl Catalog {
    pub fn fetch() -> Result<Self> {
        let agent = agent();
        let mut catalog = Catalog {
            packages: Vec::new(),
            licenses: Vec::new(),
        };
        for parts in [&Part::ALL[..2], &Part::ALL[2..]] {
            let (index, _) = parts[0].location();
            let xml = agent
                .get(&index)
                .call()
                .and_then(|mut response| response.body_mut().read_to_string())
                .context("Couldn't reach Google's download server")?;
            catalog.add_index(&xml, parts, std::env::consts::OS)?;
        }
        Ok(catalog)
    }

    fn add_index(&mut self, xml: &str, parts: &[Part], os: &str) -> Result<()> {
        let document = Document::parse(xml).context("Google's download list is unreadable")?;
        for &part in parts {
            let package = find_package(&document, part, os)
                .ok_or_else(|| anyhow!("Google no longer lists {}", part.id()))?;
            if !self.licenses.iter().any(|l| l.id == package.license) {
                let text = document
                    .descendants()
                    .find(|n| {
                        n.has_tag_name("license")
                            && n.attribute("id") == Some(package.license.as_str())
                    })
                    .and_then(|n| n.text())
                    .context("A license text is missing from Google's list")?;
                self.licenses.push(License {
                    id: package.license.clone(),
                    text: text.trim().to_owned(),
                });
            }
            self.packages.push(package);
        }
        Ok(())
    }

    pub fn missing(&self, root: &Path) -> Vec<Package> {
        self.packages
            .iter()
            .filter(|package| !package.part.installed(root))
            .cloned()
            .collect()
    }
}

fn find_package(document: &Document, part: Part, os: &str) -> Option<Package> {
    let id = part.id();
    let os = if os == "macos" { "macosx" } else { os };
    document
        .descendants()
        .filter(|n| n.has_tag_name("remotePackage") && n.attribute("path") == Some(id.as_str()))
        // channel-0 is the stable channel.
        .filter(|n| child(*n, "channelRef").and_then(|c| c.attribute("ref")) == Some("channel-0"))
        .find_map(|n| {
            let license = child(n, "uses-license")?.attribute("ref")?.to_owned();
            let archive = n.descendants().filter(|a| a.has_tag_name("archive")).find(|a| {
                child(*a, "host-os").is_none_or(|h| h.text() == Some(os))
                    && child(*a, "host-arch").is_none_or(|h| h.text() == Some("x64"))
            })?;
            let file = child(archive, "complete")?;
            Some(Package {
                part,
                size: child(file, "size")?.text()?.trim().parse().ok()?,
                sha1: child(file, "checksum")?.text()?.trim().to_lowercase(),
                url: format!("{}{}", part.location().1, child(file, "url")?.text()?.trim()),
                license,
            })
        })
}

fn child<'a, 'i>(node: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    node.children().find(|n| n.has_tag_name(name))
}

/// Shared between the installer threads and the interface.
#[derive(Debug, Default)]
pub struct Progress {
    downloaded: [AtomicU64; Part::ALL.len()],
    unpacking: AtomicUsize,
    cancelled: AtomicBool,
}

impl Progress {
    pub fn downloaded(&self) -> u64 {
        self.downloaded.iter().map(|part| part.load(Relaxed)).sum()
    }

    pub fn unpacking(&self) -> bool {
        self.unpacking.load(Relaxed) > 0
    }

    /// Stops at the next chunk. Finished downloads are kept and resumed later.
    pub fn cancel(&self) {
        self.cancelled.store(true, Relaxed);
    }

    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Relaxed)
    }
}

/// Installs whatever is missing under `root`. Safe to call again after a failure.
pub fn install(root: &Path, packages: &[Package], progress: &Progress) -> Result<()> {
    fs::create_dir_all(root.join("downloads"))
        .with_context(|| format!("Couldn't create {}", root.display()))?;
    // The emulator refuses an SDK folder that lacks this one.
    fs::create_dir_all(root.join("sdk").join("platforms"))?;

    let agent = &agent();
    let results: Vec<Result<()>> = std::thread::scope(|scope| {
        let threads: Vec<_> = packages
            .iter()
            .map(|package| scope.spawn(move || install_package(agent, root, package, progress)))
            .collect();
        threads
            .into_iter()
            .map(|t| t.join().unwrap_or_else(|_| Err(anyhow!("The installer crashed"))))
            .collect()
    });
    results.into_iter().collect()
}

fn install_package(agent: &Agent, root: &Path, package: &Package, progress: &Progress) -> Result<()> {
    let name = format!("{:?}", package.part).to_lowercase();
    let archive = root.join("downloads").join(format!("{name}-{}.zip", &package.sha1[..8]));
    let counter = &progress.downloaded[package.part as usize];
    download(agent, package, &archive, counter, progress)?;

    progress.unpacking.fetch_add(1, Relaxed);
    let unpacked = unpack(&archive, &package.part.folder(root), &root.join("downloads").join(name));
    progress.unpacking.fetch_sub(1, Relaxed);
    unpacked?;
    fs::remove_file(&archive).ok();
    Ok(())
}

fn agent() -> Agent {
    Agent::config_builder()
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .build()
        .into()
}

/// Downloads with resume: a dropped connection continues where it stopped, and
/// only repeated failures without any progress give up.
fn download(
    agent: &Agent,
    package: &Package,
    file: &Path,
    counter: &AtomicU64,
    progress: &Progress,
) -> Result<()> {
    let mut failures = 0;
    loop {
        let before = file_size(file);
        let result = download_rest(agent, package, file, counter, progress);
        ensure!(!progress.cancelled(), "Download paused");
        let Err(error) = result else { break };
        failures = if file_size(file) > before { 0 } else { failures + 1 };
        if failures >= MAX_FAILURES {
            return Err(error.context("The download keeps failing. Check your internet connection"));
        }
        std::thread::sleep(Duration::from_secs(1 << failures.min(4)));
    }
    if sha1_of(file)? != package.sha1 {
        fs::remove_file(file).ok();
        bail!("A download arrived damaged and was removed. Please try again");
    }
    Ok(())
}

fn download_rest(
    agent: &Agent,
    package: &Package,
    path: &Path,
    counter: &AtomicU64,
    progress: &Progress,
) -> Result<()> {
    let mut have = file_size(path);
    if have > package.size {
        fs::remove_file(path)?;
        have = 0;
    }
    counter.store(have, Relaxed);
    if have == package.size {
        return Ok(());
    }

    let response = agent
        .get(&package.url)
        .header("Range", format!("bytes={have}-"))
        .call()?;
    let resumed = response.status().as_u16() == 206;
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .append(resumed)
        .truncate(!resumed)
        .open(path)?;
    if !resumed {
        have = 0;
    }

    let mut body = response.into_body().into_reader();
    let mut chunk = vec![0; 256 << 10];
    while !progress.cancelled() {
        let read = body.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        file.write_all(&chunk[..read])?;
        have += read as u64;
        counter.store(have, Relaxed);
    }
    ensure!(have == package.size, "The connection closed early");
    Ok(())
}

fn file_size(path: &Path) -> u64 {
    fs::metadata(path).map_or(0, |m| m.len())
}

fn sha1_of(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hash = Sha1::new();
    let mut chunk = vec![0; 1 << 20];
    loop {
        let read = file.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        hash.update(&chunk[..read]);
    }
    Ok(hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Unpacks into a scratch folder and moves the result into place at the end, so
/// a folder that exists is always complete.
fn unpack(archive: &Path, target: &Path, scratch: &Path) -> Result<()> {
    if scratch.exists() {
        fs::remove_dir_all(scratch)?;
    }
    fs::create_dir_all(scratch)?;
    zip::ZipArchive::new(BufReader::new(File::open(archive)?))?
        .extract(scratch)
        .context("Couldn't unpack a download. Is the drive full?")?;

    let top = target.file_name().context("Bad install folder")?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    if target.exists() {
        fs::remove_dir_all(target)?;
    }
    // Antivirus scanners can hold new files open for a moment.
    let mut moved = fs::rename(scratch.join(top), target);
    for _ in 0..20 {
        if moved.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
        moved = fs::rename(scratch.join(top), target);
    }
    moved.context("Couldn't move the unpacked files into place")?;
    fs::remove_dir_all(scratch).ok();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Cursor};
    use std::net::TcpListener;

    const INDEX: &str = r#"<r:sdk xmlns:r="urn:r">
      <license id="stable" type="text"> Stable terms </license>
      <license id="preview" type="text">Preview terms</license>
      <remotePackage path="emulator">
        <uses-license ref="preview"/><channelRef ref="channel-2"/>
        <archives><archive><complete><size>9</size><checksum type="sha1">FF</checksum><url>dev.zip</url></complete>
          <host-os>windows</host-os><host-arch>x64</host-arch></archive></archives>
      </remotePackage>
      <remotePackage path="emulator">
        <uses-license ref="stable"/><channelRef ref="channel-0"/>
        <archives>
          <archive><complete><size>1</size><checksum type="sha1">AA</checksum><url>linux.zip</url></complete>
            <host-os>linux</host-os><host-arch>x64</host-arch></archive>
          <archive><complete><size>2</size><checksum type="sha1">BB</checksum><url>arm.zip</url></complete>
            <host-os>windows</host-os><host-arch>aarch64</host-arch></archive>
          <archive><complete><size>3</size><checksum type="sha1">CC</checksum><url>win.zip</url></complete>
            <host-os>windows</host-os><host-arch>x64</host-arch></archive>
        </archives>
      </remotePackage>
    </r:sdk>"#;

    #[test]
    fn picks_the_stable_build_for_this_system() {
        let mut catalog = Catalog {
            packages: Vec::new(),
            licenses: Vec::new(),
        };
        catalog.add_index(INDEX, &[Part::Emulator], "windows").unwrap();
        let package = &catalog.packages[0];
        assert_eq!((package.size, package.sha1.as_str()), (3, "cc"));
        assert_eq!(package.url, format!("{REPOSITORY}win.zip"));
        assert_eq!(catalog.licenses.len(), 1);
        assert_eq!(catalog.licenses[0].text, "Stable terms");
        assert!(catalog.add_index(INDEX, &[Part::Image], "windows").is_err());
    }

    /// Serves `data`, but drops every connection after `limit` bytes.
    fn flaky_server(data: Vec<u8>, limit: usize) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut start = 0;
                for line in BufReader::new(stream.try_clone().unwrap()).lines() {
                    let line = line.unwrap().to_lowercase();
                    if let Some(range) = line.strip_prefix("range: bytes=") {
                        start = range.trim_end_matches('-').parse().unwrap();
                    }
                    if line.is_empty() {
                        break;
                    }
                }
                let rest = &data[start..];
                let head = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    rest.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(&rest[..rest.len().min(limit)]).unwrap();
            }
        });
        format!("http://{address}/file.zip")
    }

    fn sample_zip() -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        writer.start_file(format!("platform-tools/{}", program("adb")), options).unwrap();
        writer.write_all(&vec![7; 300_000]).unwrap();
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn resumes_dropped_downloads_and_unpacks() {
        let root = std::env::temp_dir().join(format!("launcher-sdk-{}", std::process::id()));
        let data = sample_zip();
        let mut package = Package {
            part: Part::PlatformTools,
            size: data.len() as u64,
            sha1: Sha1::digest(&data).iter().map(|b| format!("{b:02x}")).collect(),
            url: flaky_server(data, 120_000),
            license: "stable".into(),
        };
        let progress = Progress::default();
        install(&root, &[package.clone()], &progress).unwrap();
        assert!(Part::PlatformTools.installed(&root));
        assert!(!installed(&root));
        assert_eq!(progress.downloaded(), package.size);
        assert_eq!(fs::read_dir(root.join("downloads")).unwrap().count(), 0);

        fs::remove_dir_all(root.join("sdk")).unwrap();
        package.sha1 = "0".repeat(40);
        let error = install(&root, &[package], &Progress::default()).unwrap_err();
        assert!(error.to_string().contains("damaged"));
        assert!(!Part::PlatformTools.installed(&root));
        fs::remove_dir_all(root).unwrap();
    }
}
