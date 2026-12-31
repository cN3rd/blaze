use core::fmt;

/// Native linking strategy for [`EmitMode::Standalone`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LinkMode {
    Full,
    Incremental,
}

impl LinkMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Incremental => "incremental",
        }
    }

    pub const fn default_for_profile(profile: Profile) -> Self {
        match profile {
            Profile::Release => Self::Full,
            Profile::Dev => Self::Incremental,
        }
    }
}

impl fmt::Display for LinkMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Cross-function LTO strategy for [`EmitMode::Standalone`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LtoMode {
    #[default]
    Thin,
    Full,
}

impl LtoMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Thin => "thin",
            Self::Full => "full",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "thin" => Some(Self::Thin),
            "full" => Some(Self::Full),
            _ => None,
        }
    }
}

impl fmt::Display for LtoMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Optimization profile, used to select the default standalone link mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Profile {
    #[default]
    Dev,
    Release,
}

/// Build output and execution strategy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum EmitMode {
    #[default]
    Jit,
    Precompiled,
    Bundle,
    Standalone {
        link: LinkMode,
        lto: LtoMode,
    },
}

impl EmitMode {
    pub const fn cli_str(self) -> &'static str {
        match self {
            Self::Jit => "jit",
            Self::Precompiled => "precompiled",
            Self::Bundle => "bundle",
            Self::Standalone { link: LinkMode::Full, .. } => "standalone:full",
            Self::Standalone { link: LinkMode::Incremental, .. } => "standalone:incremental",
        }
    }

    pub fn parse_cli_shorthand(s: &str, profile: Profile) -> Result<Self, &'static str> {
        match s {
            "jit" => Ok(Self::Jit),
            "precompiled" => Ok(Self::Precompiled),
            "bundle" => Ok(Self::Bundle),
            "standalone" => Ok(Self::Standalone {
                link: LinkMode::default_for_profile(profile),
                lto: LtoMode::Thin,
            }),
            "standalone:full" => Ok(Self::Standalone { link: LinkMode::Full, lto: LtoMode::Thin }),
            "standalone:incremental" => {
                Ok(Self::Standalone { link: LinkMode::Incremental, lto: LtoMode::Thin })
            }
            _ => Err(
                "invalid `--emit` mode (valid: `jit`, `precompiled`, `bundle`, `standalone`, `standalone:full`, `standalone:incremental`)",
            ),
        }
    }
}

impl fmt::Display for EmitMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Jit => f.write_str("jit"),
            Self::Precompiled => f.write_str("precompiled"),
            Self::Bundle => f.write_str("bundle"),
            Self::Standalone { link, lto } => write!(f, "standalone({link}, lto={lto})"),
        }
    }
}
