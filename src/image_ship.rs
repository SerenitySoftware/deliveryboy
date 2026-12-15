//! Layer-diff image shipping over SSH (`transport: ssh-layers`).
//!
//! Instead of exporting and uploading an entire multi-gigabyte image tarball on
//! every deploy, this module serves the locally built image's layers from an
//! ephemeral loopback Docker Registry v2 HTTP server and tunnels it to the
//! target with `ssh -R`. The target's `docker pull 127.0.0.1:<port>/...` skips
//! every layer digest it already holds and downloads only the changed layers —
//! with no external registry, no TLS setup, no extra tools on the target, and
//! no duplicate tarball on disk.

use crate::config::Target;
use crate::remote::shell_quote;
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const DOCKER_MANIFEST_V2: &str = "application/vnd.docker.distribution.manifest.v2+json";
const DOCKER_CONFIG_V1: &str = "application/vnd.docker.container.image.v1+json";
const DOCKER_LAYER_GZIP: &str = "application/vnd.docker.image.rootfs.diff.tar.gzip";
const OCI_LAYER_ZSTD: &str = "application/vnd.oci.image.layer.v1.tar+zstd";

#[derive(Debug, Deserialize)]
struct SaveManifestEntry {
    #[serde(rename = "Config")]
    config: String,
    #[serde(rename = "RepoTags")]
    repo_tags: Option<Vec<String>>,
    #[serde(rename = "Layers")]
    layers: Vec<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct ImageRecord {
    pub repo: String,
    pub original_tags: Vec<String>,
}

#[derive(Debug, Clone)]
struct ManifestBlob {
    digest: String,
    bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
struct FileBlob {
    path: PathBuf,
    size: u64,
    media_type: &'static str,
    is_layer: bool,
}

pub(crate) struct RegistryStore {
    pub images: Vec<ImageRecord>,
    /// Keyed by `(repo, reference)` where `reference` is `"ship"` or `"sha256:..."`.
    manifests: BTreeMap<(String, String), ManifestBlob>,
    /// Keyed by `"sha256:..."`.
    blobs: BTreeMap<String, FileBlob>,
    /// Unique layer digests across all images in this export, and their total size.
    unique_layers: BTreeMap<String, u64>,
    /// Layers actually requested via `GET /v2/.../blobs/<digest>`.
    served_layers: Mutex<HashSet<String>>,
    bytes_served: AtomicU64,
}

impl RegistryStore {
    pub fn total_layer_count(&self) -> usize {
        self.unique_layers.len()
    }

    pub fn total_layer_bytes(&self) -> u64 {
        self.unique_layers.values().copied().sum()
    }

    pub fn served_layer_count(&self) -> usize {
        self.served_layers.lock().map(|g| g.len()).unwrap_or(0)
    }

    pub fn bytes_served(&self) -> u64 {
        self.bytes_served.load(Ordering::Relaxed)
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("deliver-{prefix}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&path)
            .with_context(|| format!("could not create temp dir {}", path.display()))?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn sha256_and_size_file(path: &Path) -> Result<(String, u64)> {
    let mut file =
        File::open(path).with_context(|| format!("could not open {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok((format!("sha256:{hex}"), total))
}

enum Compression {
    Gzip,
    Zstd,
    Uncompressed,
}

fn sniff_compression(path: &Path) -> Result<Compression> {
    let mut file =
        File::open(path).with_context(|| format!("could not open {}", path.display()))?;
    let mut magic = [0u8; 4];
    let n = file.read(&mut magic)?;
    if n >= 2 && magic[0] == 0x1f && magic[1] == 0x8b {
        Ok(Compression::Gzip)
    } else if n >= 4 && magic == [0x28, 0xb5, 0x2f, 0xfd] {
        Ok(Compression::Zstd)
    } else {
        Ok(Compression::Uncompressed)
    }
}

/// Deterministically gzip an uncompressed layer tar (`gzip -n` omits filename
/// and mtime from the header so identical layers always hash to the same
/// compressed digest across deploys).
fn gzip_deterministic(src: &Path, dest: &Path) -> Result<()> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let input = File::open(src).with_context(|| format!("could not open {}", src.display()))?;
    let output =
        File::create(dest).with_context(|| format!("could not create {}", dest.display()))?;
    let status = Command::new("gzip")
        .args(["-n", "-c"])
        .stdin(Stdio::from(input))
        .stdout(Stdio::from(output))
        .status()
        .context("failed to run `gzip -n -c`")?;
    if !status.success() {
        bail!("`gzip -n -c` failed for {}", src.display());
    }
    Ok(())
}

/// Load a directory extracted from `docker save` into a serveable Registry v2
/// store. Handles both OCI layouts (Docker 25+ containerd image store, where
/// layers are already gzipped/zstd) and classic `docker save` tarballs
/// (uncompressed `layer.tar`, deterministically gzipped on load).
pub(crate) fn load_exported_images(export_dir: &Path) -> Result<RegistryStore> {
    let manifest_path = export_dir.join("manifest.json");
    let manifest_text = std::fs::read_to_string(&manifest_path)
        .with_context(|| format!("missing {}", manifest_path.display()))?;
    let entries: Vec<SaveManifestEntry> =
        serde_json::from_str(&manifest_text).context("invalid docker save manifest.json")?;
    if entries.is_empty() {
        bail!("docker save manifest.json contained no images");
    }

    let mut images = Vec::new();
    let mut manifests = BTreeMap::new();
    let mut blobs = BTreeMap::new();
    let mut unique_layers = BTreeMap::new();
    // Avoid re-compressing the same relative layer path twice when multiple
    // images in one export share a base layer.
    let mut prepared_layers: BTreeMap<String, (String, u64, &'static str)> = BTreeMap::new();
    let gz_dir = export_dir.join(".deliver-gz");
    let mut gz_counter = 0usize;

    for (idx, entry) in entries.into_iter().enumerate() {
        let config_path = export_dir.join(&entry.config);
        let (config_digest, config_size) = sha256_and_size_file(&config_path)?;
        blobs.entry(config_digest.clone()).or_insert(FileBlob {
            path: config_path,
            size: config_size,
            media_type: DOCKER_CONFIG_V1,
            is_layer: false,
        });

        let mut layer_descriptors = Vec::with_capacity(entry.layers.len());
        for rel_layer in &entry.layers {
            let (digest, size, media_type) = if let Some(cached) = prepared_layers.get(rel_layer) {
                cached.clone()
            } else {
                let raw_path = export_dir.join(rel_layer);
                let (serve_path, media_type) = match sniff_compression(&raw_path)? {
                    Compression::Gzip => (raw_path, DOCKER_LAYER_GZIP),
                    Compression::Zstd => (raw_path, OCI_LAYER_ZSTD),
                    Compression::Uncompressed => {
                        gz_counter += 1;
                        let dest = gz_dir.join(format!("layer-{gz_counter}.tar.gz"));
                        gzip_deterministic(&raw_path, &dest)?;
                        (dest, DOCKER_LAYER_GZIP)
                    }
                };
                let (digest, size) = sha256_and_size_file(&serve_path)?;
                blobs.entry(digest.clone()).or_insert(FileBlob {
                    path: serve_path,
                    size,
                    media_type,
                    is_layer: true,
                });
                unique_layers.entry(digest.clone()).or_insert(size);
                prepared_layers.insert(rel_layer.clone(), (digest.clone(), size, media_type));
                (digest, size, media_type)
            };
            layer_descriptors.push(serde_json::json!({
                "mediaType": media_type,
                "size": size,
                "digest": digest,
            }));
        }

        let manifest_json = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": DOCKER_MANIFEST_V2,
            "config": {
                "mediaType": DOCKER_CONFIG_V1,
                "size": config_size,
                "digest": config_digest,
            },
            "layers": layer_descriptors,
        });
        let manifest_bytes = serde_json::to_vec(&manifest_json)?;
        let manifest_digest = format!("sha256:{}", sha256_hex(&manifest_bytes));
        let repo = format!("deliver/img-{idx}");
        let blob = ManifestBlob {
            digest: manifest_digest.clone(),
            bytes: manifest_bytes,
        };
        manifests.insert((repo.clone(), "ship".to_string()), blob.clone());
        manifests.insert((repo.clone(), manifest_digest), blob);
        images.push(ImageRecord {
            repo,
            original_tags: entry.repo_tags.unwrap_or_default(),
        });
    }

    Ok(RegistryStore {
        images,
        manifests,
        blobs,
        unique_layers,
        served_layers: Mutex::new(HashSet::new()),
        bytes_served: AtomicU64::new(0),
    })
}

pub(crate) struct RegistryServer {
    port: u16,
    shutdown: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl RegistryServer {
    pub fn start(store: Arc<RegistryStore>) -> Result<Self> {
        let listener =
            TcpListener::bind("127.0.0.1:0").context("could not bind loopback registry port")?;
        let port = listener.local_addr()?.port();
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&shutdown);
        let handle = std::thread::spawn(move || {
            for conn in listener.incoming() {
                if stop.load(Ordering::Acquire) {
                    break;
                }
                let Ok(stream) = conn else {
                    continue;
                };
                let store = Arc::clone(&store);
                std::thread::spawn(move || {
                    let _ = handle_connection(stream, &store);
                });
            }
        });
        Ok(Self {
            port,
            shutdown,
            handle: Some(handle),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for RegistryServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        // Unblock `listener.incoming()` cleanly.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle_connection(mut stream: TcpStream, store: &RegistryStore) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(30)));
    let mut reader = BufReader::new(stream.try_clone()?);
    let peek = reader.fill_buf()?;
    if peek.is_empty() || peek[0] == 0x16 {
        // Empty EOF or TLS ClientHello (Docker probes HTTPS first on loopback
        // before falling back to HTTP): close immediately without waiting for
        // a newline, since a binary TLS ClientHello often contains no `\n` and
        // the client keeps the socket open waiting for ServerHello.
        return Ok(());
    }
    let mut request_line = Vec::new();
    let n = reader.read_until(b'\n', &mut request_line)?;
    if n == 0 {
        return Ok(());
    }
    let line = String::from_utf8_lossy(&request_line);
    let mut parts = line.split_whitespace();
    let Some(method) = parts.next() else {
        return Ok(());
    };
    let Some(raw_path) = parts.next() else {
        return Ok(());
    };
    // Drain request headers up to the blank line.
    let mut header_bytes = 0usize;
    loop {
        let mut h = Vec::new();
        let read = reader.read_until(b'\n', &mut h)?;
        header_bytes += read;
        if read == 0 || h == b"\r\n" || h == b"\n" || header_bytes > 64 * 1024 {
            break;
        }
    }

    let path = raw_path.split('?').next().unwrap_or(raw_path);
    let head_only = method == "HEAD";
    if method != "GET" && method != "HEAD" {
        return write_simple_response(&mut stream, "405 Method Not Allowed", b"");
    }

    if path == "/v2" || path == "/v2/" {
        let header = "HTTP/1.1 200 OK\r\n\
                      Docker-Distribution-Api-Version: registry/2.0\r\n\
                      Content-Type: application/json\r\n\
                      Content-Length: 2\r\n\
                      Connection: close\r\n\r\n";
        stream.write_all(header.as_bytes())?;
        if !head_only {
            stream.write_all(b"{}")?;
        }
        return stream.flush();
    }

    let Some(rest) = path.strip_prefix("/v2/") else {
        return write_simple_response(&mut stream, "404 Not Found", b"not found");
    };

    if let Some((repo, reference)) = rest.rsplit_once("/manifests/") {
        if let Some(manifest) = store
            .manifests
            .get(&(repo.to_string(), reference.to_string()))
        {
            let header = format!(
                "HTTP/1.1 200 OK\r\n\
                 Docker-Distribution-Api-Version: registry/2.0\r\n\
                 Content-Type: {DOCKER_MANIFEST_V2}\r\n\
                 Docker-Content-Digest: {}\r\n\
                 Content-Length: {}\r\n\
                 Connection: close\r\n\r\n",
                manifest.digest,
                manifest.bytes.len()
            );
            stream.write_all(header.as_bytes())?;
            if !head_only {
                stream.write_all(&manifest.bytes)?;
            }
            return stream.flush();
        }
        return write_simple_response(&mut stream, "404 Not Found", b"manifest unknown");
    }

    if let Some((_repo, digest)) = rest.rsplit_once("/blobs/") {
        if let Some(blob) = store.blobs.get(digest) {
            let header = format!(
                "HTTP/1.1 200 OK\r\n\
                 Docker-Distribution-Api-Version: registry/2.0\r\n\
                 Content-Type: {}\r\n\
                 Docker-Content-Digest: {digest}\r\n\
                 Content-Length: {}\r\n\
                 Connection: close\r\n\r\n",
                blob.media_type, blob.size
            );
            stream.write_all(header.as_bytes())?;
            if !head_only {
                if blob.is_layer {
                    if let Ok(mut guard) = store.served_layers.lock() {
                        guard.insert(digest.to_string());
                    }
                }
                let mut file = File::open(&blob.path)?;
                let mut buf = [0u8; 64 * 1024];
                loop {
                    let n = file.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    stream.write_all(&buf[..n])?;
                    if blob.is_layer {
                        store.bytes_served.fetch_add(n as u64, Ordering::Relaxed);
                    }
                }
            }
            return stream.flush();
        }
        return write_simple_response(&mut stream, "404 Not Found", b"blob unknown");
    }

    write_simple_response(&mut stream, "404 Not Found", b"not found")
}

fn write_simple_response(stream: &mut TcpStream, status: &str, body: &[u8]) -> std::io::Result<()> {
    let header = format!(
        "HTTP/1.1 {status}\r\n\
         Docker-Distribution-Api-Version: registry/2.0\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn export_docker_images(tags: &[String], dest_dir: &Path) -> Result<()> {
    let mut save = Command::new("docker")
        .arg("save")
        .args(tags)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .context("failed to run `docker save`")?;
    let save_stdout = save.stdout.take().expect("piped docker save stdout");
    let tar_status = Command::new("tar")
        .args(["-xf", "-", "-C"])
        .arg(dest_dir)
        .stdin(Stdio::from(save_stdout))
        .status()
        .context("failed to run `tar -xf` while unpacking docker save")?;
    let save_status = save.wait()?;
    if !save_status.success() {
        bail!("`docker save` failed for {}", tags.join(", "));
    }
    if !tar_status.success() {
        bail!("`tar -xf` failed while unpacking image export");
    }
    Ok(())
}

pub(crate) fn remote_pull_script(images: &[ImageRecord], remote_port: u16, sudo: bool) -> String {
    let sudo_prefix = if sudo { "sudo " } else { "" };
    let mut parts = vec!["set -e".to_string()];
    for img in images {
        let remote_ref = format!("127.0.0.1:{remote_port}/{}:ship", img.repo);
        let remote_q = shell_quote(&remote_ref);
        parts.push(format!("{sudo_prefix}docker pull {remote_q}"));
        for orig in &img.original_tags {
            let orig_q = shell_quote(orig);
            parts.push(format!("{sudo_prefix}docker tag {remote_q} {orig_q}"));
        }
        parts.push(format!(
            "{sudo_prefix}docker rmi {remote_q} >/dev/null 2>&1 || true"
        ));
    }
    parts.join("; ")
}

pub(crate) fn human_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Ship locally built Docker image(s) to `target`/`host` using layer-diff pull
/// over an SSH reverse-tunneled ephemeral loopback registry.
pub fn ship_images(
    target: &Target,
    host: &str,
    tags: &[String],
    sudo: bool,
    non_interactive: bool,
    json_mode: bool,
) -> Result<bool> {
    if tags.is_empty() {
        return Ok(true);
    }
    if target.is_local() {
        // On a local target the build already wrote directly to the target's
        // Docker daemon; verify each tag exists and skip any transfer.
        for tag in tags {
            let ok = Command::new("docker")
                .args(["image", "inspect", tag])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()?
                .success();
            if !ok {
                return Ok(false);
            }
        }
        return Ok(true);
    }

    let tmp = TempDir::new("ssh-layers")?;
    export_docker_images(tags, tmp.path())?;
    let store = Arc::new(load_exported_images(tmp.path())?);
    let server = RegistryServer::start(Arc::clone(&store))?;
    let port = server.port();
    let script = remote_pull_script(&store.images, port, sudo);

    let mut cmd = Command::new("ssh");
    cmd.args(crate::exec::ssh_args_for_run(target, non_interactive))
        .args([
            "-o",
            "ExitOnForwardFailure=yes",
            "-R",
            &format!("127.0.0.1:{port}:127.0.0.1:{port}"),
        ])
        .arg(format!("{}@{host}", target.ssh.user))
        .arg(&script);

    let ok = if json_mode {
        let out = cmd.output()?;
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            eprintln!("{}", crate::secrets::redact::scrub(line));
        }
        for line in String::from_utf8_lossy(&out.stderr).lines() {
            eprintln!("{}", crate::secrets::redact::scrub(line));
        }
        out.status.success()
    } else {
        cmd.status()?.success()
    };

    if ok {
        let total_layers = store.total_layer_count();
        let served_layers = store.served_layer_count();
        let cached_layers = total_layers.saturating_sub(served_layers);
        let summary = format!(
            "     shipped {served_layers}/{total_layers} layer(s) ({} of {}; {cached_layers} cached on target)",
            human_bytes(store.bytes_served()),
            human_bytes(store.total_layer_bytes()),
        );
        if json_mode {
            eprintln!("{summary}");
        } else {
            println!("{summary}");
        }
    }

    drop(server);
    drop(tmp);
    Ok(ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn http_request(port: u16, req: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.write_all(req.as_bytes()).unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let mut resp = String::new();
        stream.read_to_string(&mut resp).unwrap();
        resp
    }

    #[test]
    fn loads_oci_and_legacy_layers_and_serves_registry_v2_protocol() {
        let tmp = TempDir::new("registry-unit").unwrap();
        let blobs_dir = tmp.path().join("blobs/sha256");
        std::fs::create_dir_all(&blobs_dir).unwrap();

        let config_bytes =
            br#"{"architecture":"amd64","os":"linux","rootfs":{"type":"layers","diff_ids":[]}}"#;
        let config_rel = "blobs/sha256/config.json";
        std::fs::write(tmp.path().join(config_rel), config_bytes).unwrap();

        // Layer 1: already gzip-compressed (starts with 1f 8b)
        let gz_layer_bytes = b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x00\x03already-gzipped-layer";
        let gz_layer_rel = "blobs/sha256/layer1";
        std::fs::write(tmp.path().join(gz_layer_rel), gz_layer_bytes).unwrap();

        // Layer 2: uncompressed payload (simulates classic docker save layer.tar)
        let raw_layer_rel = "layer2.tar";
        std::fs::write(
            tmp.path().join(raw_layer_rel),
            b"uncompressed-layer-content",
        )
        .unwrap();

        let manifest_json = serde_json::json!([{
            "Config": config_rel,
            "RepoTags": ["example/app:latest", "example/app:v1.0.0"],
            "Layers": [gz_layer_rel, raw_layer_rel]
        }]);
        std::fs::write(
            tmp.path().join("manifest.json"),
            serde_json::to_vec(&manifest_json).unwrap(),
        )
        .unwrap();

        let store = Arc::new(load_exported_images(tmp.path()).unwrap());
        assert_eq!(store.images.len(), 1);
        assert_eq!(store.total_layer_count(), 2);
        assert_eq!(store.served_layer_count(), 0);

        let server = RegistryServer::start(Arc::clone(&store)).unwrap();
        let port = server.port();

        // 1. /v2/ handshake
        let v2 = http_request(port, "GET /v2/ HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert!(v2.starts_with("HTTP/1.1 200 OK"), "{v2}");
        assert!(v2.contains("Docker-Distribution-Api-Version: registry/2.0"));

        // 2. TLS ClientHello on loopback (no newline, socket kept open waiting
        //    for ServerHello) must close immediately rather than timing out.
        {
            let mut tls_probe = TcpStream::connect(("127.0.0.1", port)).unwrap();
            tls_probe
                .set_read_timeout(Some(std::time::Duration::from_millis(500)))
                .unwrap();
            tls_probe
                .write_all(&[0x16, 0x03, 0x01, 0x00, 0x05])
                .unwrap();
            let mut resp = [0u8; 16];
            let n = tls_probe
                .read(&mut resp)
                .expect("TLS probe should receive immediate EOF, not time out");
            assert_eq!(n, 0, "expected immediate close on TLS ClientHello");
        }

        // 3. Manifest fetch by tag
        let manifest_resp = http_request(
            port,
            "GET /v2/deliver/img-0/manifests/ship HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        );
        assert!(
            manifest_resp.starts_with("HTTP/1.1 200 OK"),
            "{manifest_resp}"
        );
        assert!(manifest_resp.contains(DOCKER_MANIFEST_V2));
        let (_, body) = manifest_resp.split_once("\r\n\r\n").unwrap();
        let doc: serde_json::Value = serde_json::from_str(body).unwrap();
        let layers = doc["layers"].as_array().unwrap();
        assert_eq!(layers.len(), 2);

        // 4. Simulate a cached base layer: only pull layer[1] (not layer[0])
        let layer1_digest = layers[1]["digest"].as_str().unwrap();
        let layer1_size = layers[1]["size"].as_u64().unwrap();
        let blob_req = format!(
            "GET /v2/deliver/img-0/blobs/{layer1_digest} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"
        );
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.write_all(blob_req.as_bytes()).unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let mut raw_resp = Vec::new();
        stream.read_to_end(&mut raw_resp).unwrap();
        assert!(raw_resp.starts_with(b"HTTP/1.1 200 OK"));
        let sep = raw_resp.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let blob_body = &raw_resp[sep + 4..];
        assert_eq!(blob_body.len() as u64, layer1_size);
        // Must be gzip-compressed (1f 8b)
        assert_eq!(&blob_body[..2], &[0x1f, 0x8b]);

        // Only 1 of 2 layers was transferred!
        assert_eq!(store.served_layer_count(), 1);
        assert_eq!(store.bytes_served(), layer1_size);
    }

    #[test]
    fn deterministic_gzip_produces_identical_digests_across_runs() {
        let tmp = TempDir::new("det-gzip").unwrap();
        let src = tmp.path().join("layer.tar");
        std::fs::write(&src, b"deterministic layer payload for cache hits").unwrap();

        let gz1 = tmp.path().join("a.tar.gz");
        let gz2 = tmp.path().join("b.tar.gz");
        gzip_deterministic(&src, &gz1).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        gzip_deterministic(&src, &gz2).unwrap();

        let (d1, s1) = sha256_and_size_file(&gz1).unwrap();
        let (d2, s2) = sha256_and_size_file(&gz2).unwrap();
        assert_eq!(d1, d2);
        assert_eq!(s1, s2);
    }

    #[test]
    fn remote_pull_script_pulls_retags_and_cleans_temp_ref() {
        let script = remote_pull_script(
            &[ImageRecord {
                repo: "deliver/img-0".into(),
                original_tags: vec!["example/app:latest".into(), "example/app:v1.2.3".into()],
            }],
            43210,
            true,
        );
        assert!(
            script.contains("sudo docker pull '127.0.0.1:43210/deliver/img-0:ship'"),
            "{script}"
        );
        assert!(
            script.contains(
                "sudo docker tag '127.0.0.1:43210/deliver/img-0:ship' 'example/app:latest'"
            ),
            "{script}"
        );
        assert!(
            script.contains(
                "sudo docker tag '127.0.0.1:43210/deliver/img-0:ship' 'example/app:v1.2.3'"
            ),
            "{script}"
        );
        assert!(
            script.contains(
                "sudo docker rmi '127.0.0.1:43210/deliver/img-0:ship' >/dev/null 2>&1 || true"
            ),
            "{script}"
        );
    }
}
