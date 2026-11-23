//! Launcher only. Every language feature comes from `unified-db schema lsp`.
use zed_extension_api::{self as zed, LanguageServerId, Result};

/// OWNER MUST SET to enable downloads: the GitHub "owner/repo" whose latest release carries
/// the per-platform assets named in editors/README.md. Empty means `unified-db` must be on PATH.
const RELEASE_REPO: &str = "";

struct UdbExtension {
    downloaded: Option<String>,
}

impl UdbExtension {
    // ponytail: the release asset is trusted on HTTPS alone; add a checksum when releases exist.
    fn download(&mut self, id: &LanguageServerId) -> Result<String> {
        if let Some(path) = &self.downloaded {
            return Ok(path.clone());
        }
        if RELEASE_REPO.is_empty() {
            return Err("the unified-db executable was not found on PATH; install unified-db".into());
        }
        let (os, arch) = zed::current_platform();
        let os = match os {
            zed::Os::Mac => "darwin",
            zed::Os::Linux => "linux",
            zed::Os::Windows => "win32",
        };
        let arch = match arch {
            zed::Architecture::Aarch64 => "arm64",
            zed::Architecture::X8664 => "x64",
            zed::Architecture::X86 => return Err("no unified-db build for 32-bit x86".into()),
        };
        let suffix = if os == "win32" { ".exe" } else { "" };
        let name = format!("unified-db-{os}-{arch}{suffix}");
        zed::set_language_server_installation_status(
            id,
            &zed::LanguageServerInstallationStatus::CheckingForUpdate,
        );
        let options = zed::GithubReleaseOptions {
            require_assets: true,
            pre_release: false,
        };
        let release = zed::latest_github_release(RELEASE_REPO, options)?;
        let asset = release
            .assets
            .iter()
            .find(|asset| asset.name == name)
            .ok_or_else(|| format!("release {} has no asset {name}", release.version))?;
        let path = format!("unified-db-{}{suffix}", release.version);
        if !std::fs::metadata(&path).is_ok_and(|m| m.is_file()) {
            zed::set_language_server_installation_status(
                id,
                &zed::LanguageServerInstallationStatus::Downloading,
            );
            zed::download_file(
                &asset.download_url,
                &path,
                zed::DownloadedFileType::Uncompressed,
            )?;
            zed::make_file_executable(&path)?;
        }
        self.downloaded = Some(path.clone());
        Ok(path)
    }
}

impl zed::Extension for UdbExtension {
    fn new() -> Self {
        Self { downloaded: None }
    }

    fn language_server_command(
        &mut self,
        id: &LanguageServerId,
        worktree: &zed::Worktree,
    ) -> Result<zed::Command> {
        let command = match worktree.which("unified-db") {
            Some(path) => path,
            None => self.download(id)?,
        };
        Ok(zed::Command {
            command,
            args: vec!["schema".into(), "lsp".into()],
            env: Vec::new(),
        })
    }
}

zed::register_extension!(UdbExtension);
