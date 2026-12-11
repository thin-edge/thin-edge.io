use std::fmt;
use std::str::FromStr;

/// The format of the timestamps a mapper adds to the messages it maps
#[derive(Debug, Clone, Copy, PartialEq, Eq, facet::Facet)]
#[facet(proxy = String)]
#[repr(u8)]
pub enum TimeFormat {
    Rfc3339,
    Unix,
}

impl FromStr for TimeFormat {
    type Err = String;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        match input {
            "rfc-3339" | "rfc3339" => Ok(Self::Rfc3339),
            "unix" => Ok(Self::Unix),
            _ => Err(format!(
                "Failed to parse flag: {input}. Supported values are: 'rfc-3339' or 'unix'"
            )),
        }
    }
}

/// Shows the format as `tedge config get` shows it, which differs from how
/// it is written to the file
impl fmt::Display for TimeFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rfc3339 => f.write_str("rfc3339"),
            Self::Unix => f.write_str("unix"),
        }
    }
}

impl TryFrom<String> for TimeFormat {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

/// Writes the format to the file as tedge_config writes it
impl From<&TimeFormat> for String {
    fn from(value: &TimeFormat) -> Self {
        match value {
            TimeFormat::Rfc3339 => "rfc-3339".to_owned(),
            TimeFormat::Unix => "unix".to_owned(),
        }
    }
}

tedge_config_engine::impl_single_value_append_remove!(TimeFormat);
