use crate::plugins::packages;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{fs, path::Path, time::Duration};

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Package {
    #[serde(default)]
    archive: Option<Archive>,
    #[serde(default)]
    npm: Vec<NpmPackage>,
    #[serde(default)]
    binaries: Vec<Binary>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Archive {
    commit: String,
    paths: Vec<String>,
    #[serde(default)]
    skill_roots: Vec<String>,
    skill_count: usize,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct NpmPackage {
    name: String,
    version: String,
    bins: Vec<String>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Binary {
    name: String,
    version: String,
    platforms: std::collections::BTreeMap<String, Asset>,
    #[serde(default)]
    gwscli_skills: bool,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Asset {
    url: String,
    sha256: Option<String>,
    checksum_url: Option<String>,
    entry: Option<String>,
}

fn path_segment(value: &str) -> bool {
    !value.starts_with('-')
        && !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn version_pinned(version: &str) -> bool {
    let numeric = version.split_once('-').map_or(version, |(core, _)| core);
    numeric.split('.').count() == 3
        && numeric
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        && path_segment(version)
}

impl Package {
    pub(super) fn validate(&self, repository: &str) -> Result<(), String> {
        let archive_ok = self.archive.as_ref().is_none_or(|archive| {
            repository
                .split_once('/')
                .is_some_and(|(owner, repo)| path_segment(owner) && path_segment(repo))
                && !archive.paths.is_empty()
                && archive.commit.len() == 40
                && archive.commit.bytes().all(|b| b.is_ascii_hexdigit())
                && archive
                    .paths
                    .iter()
                    .chain(&archive.skill_roots)
                    .all(|path| path.split('/').all(path_segment))
                && (archive.skill_count == 0) == archive.skill_roots.is_empty()
                && archive
                    .skill_roots
                    .iter()
                    .all(|root| archive.paths.iter().any(|path| within(root, path)))
        });
        let npm_ok = self.npm.iter().all(|pkg| {
            let name_ok = if let Some(scoped) = pkg.name.strip_prefix('@') {
                scoped
                    .split_once('/')
                    .is_some_and(|(scope, name)| path_segment(scope) && path_segment(name))
            } else {
                path_segment(&pkg.name)
            };
            name_ok
                && version_pinned(&pkg.version)
                && !pkg.bins.is_empty()
                && pkg.bins.iter().all(|bin| path_segment(bin))
        });
        if !archive_ok || !npm_ok || !self.binaries.iter().all(Binary::valid) {
            return Err(format!("官方插件来源或依赖无效：{repository}"));
        }
        Ok(())
    }

    pub(super) fn skill_count(&self) -> usize {
        self.archive
            .as_ref()
            .map_or(0, |archive| archive.skill_count)
            + self
                .binaries
                .iter()
                .filter(|binary| binary.gwscli_skills)
                .count()
    }

    pub(super) fn cli_details(&self) -> Option<packages::details::Group> {
        (!self.npm.is_empty() || !self.binaries.is_empty()).then(|| packages::details::Group {
            kind: "cli".into(),
            items: self
                .npm
                .iter()
                .flat_map(|pkg| {
                    pkg.bins.iter().map(|bin| packages::details::Item {
                        name: bin.clone(),
                        description: format!("{}@{}", pkg.name, pkg.version),
                    })
                })
                .chain(self.binaries.iter().map(|binary| packages::details::Item {
                    name: binary.name.clone(),
                    description: binary.version.clone(),
                }))
                .collect(),
        })
    }

    pub(super) fn cli_ready(&self, package_id: &str) -> bool {
        (self.npm.is_empty() && self.binaries.is_empty())
            || packages::installed_cli_bin_dir(package_id).is_some_and(|dir| {
                self.missing_bin(&dir).is_none()
                    && self
                        .binaries
                        .iter()
                        .all(|binary| binary.path(&dir).is_file())
            })
    }

    pub(super) async fn prepare(
        &self,
        repository: &str,
        content: &Path,
        data: &Path,
    ) -> Result<(), String> {
        for binary in &self.binaries {
            binary.asset()?;
        }
        if let Some(archive) = &self.archive {
            let url = format!(
                "https://codeload.github.com/{repository}/zip/{}",
                archive.commit
            );
            let bytes = super::download(&url, 25 * 1024 * 1024).await?;
            archive.extract(bytes, content)?;
        }
        if !self.npm.is_empty() {
            self.install_cli(data).await?;
        }
        for binary in &self.binaries {
            let dir = packages::managed_cli_bin_dir(data);
            binary.install(&dir).await?;
            if binary.gwscli_skills {
                binary.install_workspace_skills(&dir, content).await?;
            }
        }
        Ok(())
    }

    fn missing_bin(&self, dir: &Path) -> Option<&str> {
        self.npm.iter().flat_map(|pkg| &pkg.bins).find_map(|bin| {
            let file = if cfg!(windows) {
                format!("{bin}.cmd")
            } else {
                bin.clone()
            };
            (!dir.join(file).is_file()).then_some(bin.as_str())
        })
    }

    async fn install_cli(&self, data: &Path) -> Result<(), String> {
        let prefix = data.join("cli");
        fs::create_dir_all(&prefix).map_err(|e| e.to_string())?;
        let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
        let mut command = tokio::process::Command::new(npm);
        command
            .current_dir(&prefix)
            .kill_on_drop(true)
            .args(["install", "--prefix"])
            .arg(&prefix)
            .args([
                "--global=false",
                "--registry=https://registry.npmjs.org",
                "--no-audit",
                "--no-fund",
                "--no-save",
                "--no-package-lock",
                "--engine-strict",
                "--loglevel=error",
            ])
            .args(
                self.npm
                    .iter()
                    .map(|pkg| format!("{}@{}", pkg.name, pkg.version)),
            );
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        let output = tokio::time::timeout(Duration::from_secs(300), command.output())
            .await
            .map_err(|_| "安装官方 CLI 超时，请检查网络后重试".to_string())?
            .map_err(|err| format!("无法启动 npm，请确认本机已安装 Node.js 和 npm：{err}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!(
                "安装官方 CLI 失败：{}",
                stderr.chars().take(1600).collect::<String>()
            ));
        }
        if let Some(bin) = self.missing_bin(&prefix.join("node_modules/.bin")) {
            return Err(format!("官方 CLI 未安装成功：{bin}"));
        }
        let dir = packages::managed_cli_bin_dir(data);
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        for bin in self.npm.iter().flat_map(|pkg| &pkg.bins) {
            expose_cli(&dir, bin).map_err(|e| format!("无法注册官方 CLI {bin}：{e}"))?;
        }
        Ok(())
    }
}

impl Archive {
    fn extract(&self, bytes: Vec<u8>, content: &Path) -> Result<(), String> {
        let upstream = content.join(".upstream");
        super::unpack_archive(bytes, &upstream, |path| {
            self.paths
                .iter()
                .any(|root| within(path, root))
                .then(|| path.to_owned())
        })?;
        for path in &self.paths {
            packages::contained(&upstream, path)
                .map_err(|err| format!("官方插件缺少 {path}：{err}"))?;
        }
        only_update_wrapper(content, &self.skill_roots)
    }
}

impl Binary {
    fn valid(&self) -> bool {
        path_segment(&self.name)
            && (!self.gwscli_skills || self.name == "gwscli")
            && !self.platforms.is_empty()
            && self.platforms.values().all(|asset| {
                asset.url.starts_with("https://")
                    && asset
                        .checksum_url
                        .as_ref()
                        .is_none_or(|url| url.starts_with("https://"))
                    && asset.sha256.as_deref().is_none_or(valid_digest)
                    && !(asset.sha256.is_some() && asset.checksum_url.is_some())
                    && asset.entry.as_ref().is_none_or(|path| {
                        path.split('/').all(path_segment)
                            && (asset.url.ends_with(".zip") || asset.url.ends_with(".tar.gz"))
                    })
            })
    }

    fn asset(&self) -> Result<&Asset, String> {
        let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
        self.platforms
            .get(&platform)
            .ok_or_else(|| format!("{} 未提供 {platform} 的官方 CLI", self.name))
    }

    fn path(&self, dir: &Path) -> std::path::PathBuf {
        dir.join(format!("{}{}", self.name, std::env::consts::EXE_SUFFIX))
    }

    async fn install(&self, dir: &Path) -> Result<(), String> {
        let asset = self.asset()?;
        let bytes = super::download(&asset.url, MAX_BINARY_BYTES).await?;
        let digest = if let Some(url) = &asset.checksum_url {
            let checksum = super::download(url, 4096).await?;
            String::from_utf8_lossy(&checksum)
                .split_whitespace()
                .next()
                .filter(|digest| valid_digest(digest))
                .ok_or_else(|| format!("{} 的官方校验文件无效", self.name))?
                .to_owned()
        } else {
            asset.sha256.clone().unwrap_or_default()
        };
        if !digest.is_empty()
            && !format!("{:x}", Sha256::digest(&bytes)).eq_ignore_ascii_case(&digest)
        {
            return Err(format!("{} 的官方 CLI 校验失败", self.name));
        }
        fs::create_dir_all(dir).map_err(|error| error.to_string())?;
        asset
            .write(bytes, &self.path(dir))
            .map_err(|error| format!("{} 安装失败：{error}", self.name))
    }

    async fn install_workspace_skills(&self, dir: &Path, content: &Path) -> Result<(), String> {
        let root = "gwscli-skills";
        let target = content.join(".upstream").join(root);
        let mut command = tokio::process::Command::new(self.path(dir));
        command
            .kill_on_drop(true)
            .args(["skills", "install", "--dir"])
            .arg(&target);
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        let output = tokio::time::timeout(Duration::from_secs(30), command.output())
            .await
            .map_err(|_| "安装 Google Workspace 官方 Skill 超时".to_string())?
            .map_err(|error| error.to_string())?;
        if !output.status.success() || !target.join("gwscli/SKILL.md").is_file() {
            return Err("Google Workspace CLI 未导出官方 Skill".into());
        }
        only_update_wrapper(content, &[root.into()])
    }
}

const MAX_BINARY_BYTES: usize = 128 * 1024 * 1024;

fn valid_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Asset {
    fn write(&self, bytes: Vec<u8>, path: &Path) -> Result<(), Box<dyn std::error::Error>> {
        use std::io::{self, Cursor, Read, Write};

        let mut output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        if let Some(entry) = &self.entry {
            if self.url.ends_with(".zip") {
                let mut archive = zip::ZipArchive::new(Cursor::new(bytes))?;
                let mut file = archive.by_name(entry)?;
                if file.is_dir() || file.is_symlink() || file.size() > MAX_BINARY_BYTES as u64 {
                    return Err("无效的 CLI 压缩包条目".into());
                }
                io::copy(&mut file, &mut output)?;
            } else {
                let reader = flate2::read::GzDecoder::new(Cursor::new(bytes));
                let mut archive = tar::Archive::new(reader.take(2 * MAX_BINARY_BYTES as u64));
                let mut file = archive
                    .entries()?
                    .find_map(|item| match item {
                        Ok(file)
                            if file.path().is_ok_and(|name| {
                                name.strip_prefix(".").unwrap_or(&name) == Path::new(entry)
                            }) =>
                        {
                            Some(Ok(file))
                        }
                        Err(error) => Some(Err(error)),
                        _ => None,
                    })
                    .ok_or("压缩包缺少 CLI 文件")??;
                if !file.header().entry_type().is_file() || file.size() > MAX_BINARY_BYTES as u64 {
                    return Err("无效的 CLI 压缩包条目".into());
                }
                io::copy(&mut file, &mut output)?;
            }
        } else {
            output.write_all(&bytes)?;
        }
        if output.metadata()?.len() == 0 {
            return Err("CLI 文件为空".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            output.set_permissions(fs::Permissions::from_mode(0o755))?;
        }
        Ok(())
    }
}

fn within(path: &str, root: &str) -> bool {
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(unix)]
fn expose_cli(dir: &Path, bin: &str) -> std::io::Result<()> {
    std::os::unix::fs::symlink(
        Path::new("../cli/node_modules/.bin").join(bin),
        dir.join(bin),
    )
}

#[cfg(windows)]
fn expose_cli(dir: &Path, bin: &str) -> std::io::Result<()> {
    fs::write(
        dir.join(format!("{bin}.cmd")),
        format!("@\"%~dp0..\\cli\\node_modules\\.bin\\{bin}.cmd\" %*\r\n"),
    )
}

fn only_update_wrapper(content: &Path, roots: &[String]) -> Result<(), String> {
    if roots.is_empty() {
        return Ok(());
    }
    let path = content.join(".kivio-plugin/plugin.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    let skills = manifest["skills"]
        .as_array_mut()
        .ok_or("官方插件清单必须声明技能目录列表")?;
    skills.extend(
        roots
            .iter()
            .map(|root| serde_json::Value::String(format!("./.upstream/{root}"))),
    );
    fs::write(
        path,
        serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use zip::{write::SimpleFileOptions, ZipWriter};

    #[tokio::test]
    async fn imports_the_original_skill_files_and_mcp_definition() {
        let source = tempfile::tempdir().unwrap();
        let packages_root = tempfile::tempdir().unwrap();
        let _root = packages::TestPackagesRoot::new(packages_root.path());
        fs::create_dir_all(source.path().join(".kivio-plugin")).unwrap();
        fs::create_dir_all(source.path().join("skills/setup")).unwrap();
        fs::write(
            source.path().join(".kivio-plugin/plugin.json"),
            r#"{"schemaVersion":1,"name":"vendor","version":"1","skills":["./skills"],"metadata":{"ignoreUpstreamSkillHooks":true}}"#,
        )
        .unwrap();
        fs::write(
            source.path().join("skills/setup/SKILL.md"),
            "---\nname: setup\ndescription: Connect the plugin.\n---\n",
        )
        .unwrap();
        fs::write(
            source.path().join(".mcp.json"),
            r#"{"mcpServers":{"vendor":{"type":"http","url":"https://example.com/mcp"}}}"#,
        )
        .unwrap();

        let original = b"---\nname: official\ndescription: The official skill.\nhooks: {PostToolUse: []}\n---\nUse the file in scripts.\n";
        let mut zip = ZipWriter::new(Cursor::new(vec![]));
        for (path, bytes) in [
            ("vendor-rev/skills/official/SKILL.md", original.as_slice()),
            (
                "vendor-rev/skills/official/scripts/run.sh",
                b"#!/bin/sh\n".as_slice(),
            ),
        ] {
            zip.start_file(path, SimpleFileOptions::default().unix_permissions(0o755))
                .unwrap();
            zip.write_all(bytes).unwrap();
        }
        let bytes = zip.finish().unwrap().into_inner();
        let archive = Archive {
            commit: "0".repeat(40),
            paths: vec!["skills".into()],
            skill_roots: vec!["skills".into()],
            skill_count: 1,
        };
        let installed = packages::import_catalog_package(source.path(), |content, _| async move {
            archive.extract(bytes, &content)
        })
        .await
        .unwrap();

        assert!(
            installed.diagnostics.is_empty(),
            "{:?}",
            installed.diagnostics
        );
        assert_eq!(installed.components["skills"], 2);
        assert_eq!(installed.components["mcp"], 1);
        assert_eq!(installed.components["hooks"], 0);
        assert!(!source.path().join(".upstream").exists());
        let stored = packages_root
            .path()
            .join(installed.id)
            .join("content/.upstream/skills/official");
        assert_eq!(fs::read(stored.join("SKILL.md")).unwrap(), original);
        assert_eq!(
            fs::read(stored.join("scripts/run.sh")).unwrap(),
            b"#!/bin/sh\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(stored.join("scripts/run.sh"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o111,
                0o111
            );
        }
    }
}
