use anyhow::{bail, Result};

use crate::install::is_musl;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BuildTarget {
    pub triple: &'static str,
    pub os: &'static str,
    pub arch: &'static str,
    pub libc: Option<&'static str>,
    pub wheel_platform: &'static str,
}

pub const SUPPORTED_TARGETS: &[BuildTarget] = &[
    BuildTarget {
        triple: "x86_64-unknown-linux-gnu",
        os: "linux",
        arch: "x86_64",
        libc: Some("gnu"),
        wheel_platform: "manylinux_2_28_x86_64",
    },
    BuildTarget {
        triple: "aarch64-unknown-linux-gnu",
        os: "linux",
        arch: "aarch64",
        libc: Some("gnu"),
        wheel_platform: "manylinux_2_28_aarch64",
    },
    BuildTarget {
        triple: "x86_64-unknown-linux-musl",
        os: "linux",
        arch: "x86_64",
        libc: Some("musl"),
        wheel_platform: "musllinux_1_2_x86_64",
    },
    BuildTarget {
        triple: "aarch64-unknown-linux-musl",
        os: "linux",
        arch: "aarch64",
        libc: Some("musl"),
        wheel_platform: "musllinux_1_2_aarch64",
    },
    BuildTarget {
        triple: "armv7-unknown-linux-gnueabihf",
        os: "linux",
        arch: "arm",
        libc: Some("gnu"),
        wheel_platform: "manylinux_2_31_armv7l",
    },
    BuildTarget {
        triple: "powerpc64le-unknown-linux-gnu",
        os: "linux",
        arch: "powerpc64",
        libc: Some("gnu"),
        wheel_platform: "manylinux_2_28_ppc64le",
    },
    BuildTarget {
        triple: "s390x-unknown-linux-gnu",
        os: "linux",
        arch: "s390x",
        libc: Some("gnu"),
        wheel_platform: "manylinux_2_28_s390x",
    },
    BuildTarget {
        triple: "riscv64gc-unknown-linux-gnu",
        os: "linux",
        arch: "riscv64",
        libc: Some("gnu"),
        wheel_platform: "manylinux_2_39_riscv64",
    },
    BuildTarget {
        triple: "x86_64-apple-darwin",
        os: "darwin",
        arch: "x86_64",
        libc: None,
        wheel_platform: "macosx_10_12_x86_64",
    },
    BuildTarget {
        triple: "aarch64-apple-darwin",
        os: "darwin",
        arch: "aarch64",
        libc: None,
        wheel_platform: "macosx_11_0_arm64",
    },
    BuildTarget {
        triple: "x86_64-pc-windows-msvc",
        os: "windows",
        arch: "x86_64",
        libc: None,
        wheel_platform: "win_amd64",
    },
    BuildTarget {
        triple: "aarch64-pc-windows-msvc",
        os: "windows",
        arch: "aarch64",
        libc: None,
        wheel_platform: "win_arm64",
    },
    BuildTarget {
        triple: "i686-pc-windows-msvc",
        os: "windows",
        arch: "x86",
        libc: None,
        wheel_platform: "win32",
    },
];

impl BuildTarget {
    /// Resolves a configured `triple` to a supported target for `system`.
    /// Errors if the triple is unknown or belongs to a different OS section.
    pub fn parse(system: &str, triple: &str) -> Result<&'static Self> {
        let os = system.to_ascii_lowercase();
        let target = SUPPORTED_TARGETS
            .iter()
            .find(|target| target.triple == triple)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Unsupported target {triple:?}; supported targets: {}",
                    supported_target_names()
                )
            })?;
        if target.os != os {
            bail!("Target {triple:?} belongs to [{}], not [{os}]", target.os);
        }
        Ok(target)
    }

    /// Returns all supported targets for the given OS name (case-insensitive).
    pub fn for_os(system: &str) -> Vec<&'static Self> {
        let os = system.to_ascii_lowercase();
        SUPPORTED_TARGETS
            .iter()
            .filter(|target| target.os == os)
            .collect()
    }

    /// Detects the host build target from the running OS/architecture.
    /// Errors on unsupported hosts.
    pub fn current() -> Result<&'static Self> {
        let os = std::env::consts::OS;
        let arch = std::env::consts::ARCH;
        let triple = match (os, arch) {
            ("macos", "aarch64") => "aarch64-apple-darwin",
            ("macos", "x86_64") => "x86_64-apple-darwin",
            ("windows", "x86_64") => "x86_64-pc-windows-msvc",
            ("windows", "aarch64") => "aarch64-pc-windows-msvc",
            ("windows", "x86") => "i686-pc-windows-msvc",
            ("linux", "x86_64") if is_musl() => "x86_64-unknown-linux-musl",
            ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
            ("linux", "aarch64") if is_musl() => "aarch64-unknown-linux-musl",
            ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
            ("linux", "arm") if is_musl() => "armv7-unknown-linux-musleabihf",
            ("linux", "arm") => "armv7-unknown-linux-gnueabihf",
            ("linux", "powerpc64") => "powerpc64le-unknown-linux-gnu",
            ("linux", "s390x") => "s390x-unknown-linux-gnu",
            ("linux", "riscv64") => "riscv64gc-unknown-linux-gnu",
            _ => bail!("Unsupported host platform: {os}/{arch}"),
        };
        SUPPORTED_TARGETS
            .iter()
            .find(|target| target.triple == triple)
            .ok_or_else(|| anyhow::anyhow!("Unsupported host target: {triple}"))
    }

    /// Whether this target matches the detected host (false if the host is unsupported).
    pub fn is_host(self) -> bool {
        Self::current().is_ok_and(|host| host.triple == self.triple)
    }

    pub fn is_windows(self) -> bool {
        self.os == "windows"
    }

    pub fn is_macos(self) -> bool {
        self.os == "darwin"
    }

    pub fn is_linux(self) -> bool {
        self.os == "linux"
    }

    pub fn is_musl(self) -> bool {
        self.libc == Some("musl")
    }

    /// The OS name used by uv (`macos`, `windows`, or `linux`).
    pub fn uv_os_name(self) -> &'static str {
        match self.os {
            "darwin" => "macos",
            "windows" => "windows",
            _ => "linux",
        }
    }

    /// The architecture name used by uv (`armv7`, `powerpc64le`, or the Rust arch).
    pub fn uv_arch_name(self) -> &'static str {
        match self.arch {
            "arm" => "armv7",
            "powerpc64" => "powerpc64le",
            other => other,
        }
    }

    pub fn executable_suffix(self) -> &'static str {
        if self.is_windows() {
            ".exe"
        } else {
            ""
        }
    }

    pub fn launcher_host_name(self) -> &'static str {
        if self.is_windows() {
            "ivaldi-launcher.exe"
        } else {
            "ivaldi-launcher"
        }
    }

    /// The display name for the target's OS (`Darwin`, `Windows`, or `Linux`).
    pub fn system_name(self) -> &'static str {
        match self.os {
            "darwin" => "Darwin",
            "windows" => "Windows",
            _ => "Linux",
        }
    }

    /// A friendly, non-technical platform name for progress output.
    pub fn display_name(self) -> String {
        let base = match (self.os, self.arch) {
            ("darwin", "aarch64") => "macOS (Apple Silicon)".to_string(),
            ("darwin", "x86_64") => "macOS (Intel)".to_string(),
            ("windows", "x86_64") => "Windows (64-bit)".to_string(),
            ("windows", "aarch64") => "Windows (ARM64)".to_string(),
            ("windows", "x86") => "Windows (32-bit)".to_string(),
            ("linux", "x86_64") => "Linux (64-bit)".to_string(),
            ("linux", "aarch64") => "Linux (ARM64)".to_string(),
            ("linux", "arm") => "Linux (ARM)".to_string(),
            ("linux", "powerpc64") => "Linux (PowerPC)".to_string(),
            ("linux", "s390x") => "Linux (s390x)".to_string(),
            ("linux", "riscv64") => "Linux (RISC-V)".to_string(),
            (os, arch) => format!("{os} ({arch})"),
        };
        if self.is_musl() {
            format!("{base}, musl")
        } else {
            base
        }
    }

    /// Platform tags to pass to pip when resolving wheels for this target.
    ///
    /// pip treats an explicit `--platform` value as an exact tag and does not expand
    /// PEP 600 manylinux or PEP 656 musllinux compatibility. Emit every compatible
    /// older tag (and the legacy aliases) so wheels published for older baselines are
    /// selected.
    pub fn pip_platforms(self) -> Vec<String> {
        let platform = self.wheel_platform;
        if let Some(rest) = platform.strip_prefix("manylinux_2_") {
            if let Some((minor, arch)) = rest.split_once('_') {
                if let Ok(minor) = minor.parse::<u32>() {
                    let mut tags = Vec::new();
                    for version in (5..=minor).rev() {
                        tags.push(format!("manylinux_2_{version}_{arch}"));
                    }
                    if matches!(arch, "x86_64" | "i686") {
                        tags.push(format!("manylinux1_{arch}"));
                    }
                    if minor >= 12 && matches!(arch, "x86_64" | "i686") {
                        tags.push(format!("manylinux2010_{arch}"));
                    }
                    if minor >= 17
                        && matches!(
                            arch,
                            "x86_64" | "i686" | "aarch64" | "armv7l" | "ppc64le" | "s390x"
                        )
                    {
                        tags.push(format!("manylinux2014_{arch}"));
                    }
                    return tags;
                }
            }
        }
        if let Some(rest) = platform.strip_prefix("musllinux_1_") {
            if let Some((minor, arch)) = rest.split_once('_') {
                if let Ok(minor) = minor.parse::<u32>() {
                    let mut tags = Vec::new();
                    for version in (0..=minor).rev() {
                        tags.push(format!("musllinux_1_{version}_{arch}"));
                    }
                    return tags;
                }
            }
        }
        vec![platform.to_string()]
    }

    /// Platform value accepted by `uv pip compile --python-platform`.
    ///
    /// uv does not support every Rust target triple. Return `None` for targets it
    /// cannot describe so callers can fall back to universal resolution.
    pub fn uv_platform(self) -> Option<&'static str> {
        match self.triple {
            "x86_64-unknown-linux-gnu" => Some("x86_64-manylinux_2_28"),
            "aarch64-unknown-linux-gnu" => Some("aarch64-manylinux_2_28"),
            "x86_64-unknown-linux-musl" => Some("x86_64-unknown-linux-musl"),
            "aarch64-unknown-linux-musl" => Some("aarch64-unknown-linux-musl"),
            "riscv64gc-unknown-linux-gnu" => Some("riscv64-unknown-linux"),
            "x86_64-apple-darwin" => Some("x86_64-apple-darwin"),
            "aarch64-apple-darwin" => Some("aarch64-apple-darwin"),
            "x86_64-pc-windows-msvc" => Some("x86_64-pc-windows-msvc"),
            "aarch64-pc-windows-msvc" => Some("aarch64-pc-windows-msvc"),
            "i686-pc-windows-msvc" => Some("i686-pc-windows-msvc"),
            _ => None,
        }
    }
}

/// A comma-separated list of supported target triples, for error messages.
pub fn supported_target_names() -> String {
    SUPPORTED_TARGETS
        .iter()
        .map(|target| target.triple)
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_filters_targets_by_os() -> Result<(), Box<dyn std::error::Error>> {
        let target = BuildTarget::parse("Linux", "aarch64-unknown-linux-gnu")?;
        assert_eq!(target.arch, "aarch64");
        assert!(target.is_linux());
        assert!(!target.is_windows());
        assert_eq!(target.uv_os_name(), "linux");
        assert_eq!(target.uv_arch_name(), "aarch64");
        assert_eq!(target.executable_suffix(), "");
        assert_eq!(target.launcher_host_name(), "ivaldi-launcher");

        let windows = BuildTarget::parse("windows", "i686-pc-windows-msvc")?;
        assert_eq!(windows.arch, "x86");
        assert_eq!(windows.executable_suffix(), ".exe");
        assert_eq!(windows.launcher_host_name(), "ivaldi-launcher.exe");

        assert!(BuildTarget::parse("darwin", "x86_64-unknown-linux-gnu").is_err());
        assert!(BuildTarget::parse("linux", "not-a-target").is_err());
        assert!(BuildTarget::for_os("linux")
            .iter()
            .all(|target| target.is_linux()));
        assert!(BuildTarget::for_os("plan9").is_empty());
        Ok(())
    }

    #[test]
    fn maps_uv_arch_and_libc_names() -> Result<(), Box<dyn std::error::Error>> {
        let arm = BuildTarget::parse("linux", "armv7-unknown-linux-gnueabihf")?;
        assert_eq!(arm.uv_arch_name(), "armv7");
        assert!(!arm.is_musl());
        let musl = BuildTarget::parse("linux", "x86_64-unknown-linux-musl")?;
        assert!(musl.is_musl());
        let ppc = BuildTarget::parse("linux", "powerpc64le-unknown-linux-gnu")?;
        assert_eq!(ppc.uv_arch_name(), "powerpc64le");
        let mac = BuildTarget::parse("darwin", "aarch64-apple-darwin")?;
        assert_eq!(mac.uv_os_name(), "macos");
        assert_eq!(mac.uv_arch_name(), "aarch64");
        let windows = BuildTarget::parse("windows", "x86_64-pc-windows-msvc")?;
        assert_eq!(windows.uv_os_name(), "windows");
        assert_eq!(windows.uv_arch_name(), "x86_64");
        assert_eq!(mac.display_name(), "macOS (Apple Silicon)");
        assert_eq!(windows.display_name(), "Windows (64-bit)");
        assert_eq!(musl.display_name(), "Linux (64-bit), musl");
        assert_eq!(arm.display_name(), "Linux (ARM)");
        assert_eq!(ppc.display_name(), "Linux (PowerPC)");
        let s390 = BuildTarget::parse("linux", "s390x-unknown-linux-gnu")?;
        assert_eq!(s390.display_name(), "Linux (s390x)");
        let riscv = BuildTarget::parse("linux", "riscv64gc-unknown-linux-gnu")?;
        assert_eq!(riscv.display_name(), "Linux (RISC-V)");
        let linux_arm64 = BuildTarget::parse("linux", "aarch64-unknown-linux-gnu")?;
        assert_eq!(linux_arm64.display_name(), "Linux (ARM64)");
        let windows_arm = BuildTarget::parse("windows", "aarch64-pc-windows-msvc")?;
        assert_eq!(windows_arm.display_name(), "Windows (ARM64)");
        let windows_x86 = BuildTarget::parse("windows", "i686-pc-windows-msvc")?;
        assert_eq!(windows_x86.display_name(), "Windows (32-bit)");
        let intel_mac = BuildTarget::parse("darwin", "x86_64-apple-darwin")?;
        assert_eq!(intel_mac.display_name(), "macOS (Intel)");
        let linux_x86 = BuildTarget::parse("linux", "x86_64-unknown-linux-gnu")?;
        assert_eq!(linux_x86.display_name(), "Linux (64-bit)");
        let fallback = BuildTarget {
            triple: "unknown",
            os: "plan9",
            arch: "mips",
            libc: None,
            wheel_platform: "any",
        };
        assert_eq!(fallback.display_name(), "plan9 (mips)");
        Ok(())
    }

    #[test]
    fn expands_pip_platform_tags_for_manylinux_and_musllinux(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let glibc = BuildTarget::parse("linux", "aarch64-unknown-linux-gnu")?;
        let tags = glibc.pip_platforms();
        assert!(tags.contains(&"manylinux_2_28_aarch64".to_string()));
        assert!(tags.contains(&"manylinux_2_17_aarch64".to_string()));
        assert!(tags.contains(&"manylinux2014_aarch64".to_string()));
        assert!(!tags.contains(&"manylinux2010_aarch64".to_string()));

        let x86 = BuildTarget::parse("linux", "x86_64-unknown-linux-gnu")?;
        let tags = x86.pip_platforms();
        assert!(tags.contains(&"manylinux1_x86_64".to_string()));
        assert!(tags.contains(&"manylinux2010_x86_64".to_string()));
        assert!(tags.contains(&"manylinux2014_x86_64".to_string()));

        let musl = BuildTarget::parse("linux", "aarch64-unknown-linux-musl")?;
        let tags = musl.pip_platforms();
        assert!(tags.contains(&"musllinux_1_2_aarch64".to_string()));
        assert!(tags.contains(&"musllinux_1_1_aarch64".to_string()));

        let mac = BuildTarget::parse("darwin", "aarch64-apple-darwin")?;
        assert_eq!(mac.pip_platforms(), vec!["macosx_11_0_arm64"]);
        assert_eq!(mac.uv_platform(), Some("aarch64-apple-darwin"));
        assert_eq!(glibc.uv_platform(), Some("aarch64-manylinux_2_28"));
        let armv7 = BuildTarget::parse("linux", "armv7-unknown-linux-gnueabihf")?;
        assert_eq!(armv7.uv_platform(), None);
        assert!(armv7
            .pip_platforms()
            .contains(&"manylinux_2_31_armv7l".to_string()));
        Ok(())
    }
}
