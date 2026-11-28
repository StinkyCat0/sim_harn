//! Identifier newtypes. Parsing is the only constructor, so an invalid id
//! cannot reach a DTO; serde goes through the same check.

use std::fmt;
use std::sync::LazyLock;

use regex::Regex;
use serde::de::{self, Deserialize, Deserializer};
use serde::ser::{Serialize, Serializer};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdError {
    RunId(String),
    TurnId(String),
    StepId(String),
    ProblemId(String),
    AttemptId(String),
    HarnessDigest(String),
    CaseId(String),
    BundleId(String),
}

impl fmt::Display for IdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (kind, value) = match self {
            IdError::RunId(v) => ("run id", v),
            IdError::TurnId(v) => ("turn id", v),
            IdError::StepId(v) => ("step id", v),
            IdError::ProblemId(v) => ("problem id", v),
            IdError::AttemptId(v) => ("attempt id", v),
            IdError::HarnessDigest(v) => ("harness digest", v),
            IdError::CaseId(v) => ("case id", v),
            IdError::BundleId(v) => ("bundle id", v),
        };
        write!(f, "invalid {kind}: `{value}`")
    }
}

impl std::error::Error for IdError {}

macro_rules! id_type {
    ($name:ident, $variant:ident, $pattern:expr) => {
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(String);

        impl $name {
            pub fn parse(raw: &str) -> Result<Self, IdError> {
                static PATTERN: LazyLock<Regex> =
                    LazyLock::new(|| Regex::new($pattern).expect("literal regex"));
                if PATTERN.is_match(raw) {
                    Ok(Self(raw.to_string()))
                } else {
                    Err(IdError::$variant(raw.to_string()))
                }
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let raw = String::deserialize(deserializer)?;
                Self::parse(&raw).map_err(de::Error::custom)
            }
        }
    };
}

id_type!(RunId, RunId, r"^run-[0-9]{13}-[0-9a-f]{6}$");
id_type!(TurnId, TurnId, r"^run-[0-9]{13}-[0-9a-f]{6}:t[0-9]+$");
id_type!(
    StepId,
    StepId,
    r"^run-[0-9]{13}-[0-9a-f]{6}:t[0-9]+:s[0-9]+$"
);
id_type!(ProblemId, ProblemId, r"^P[0-9]+$");
id_type!(AttemptId, AttemptId, r"^P[0-9]+:a[0-9]+$");
id_type!(HarnessDigest, HarnessDigest, r"^sha256:[0-9a-f]{64}$");
id_type!(CaseId, CaseId, r"^[a-z0-9_]+$");
id_type!(BundleId, BundleId, r"^[a-z0-9][a-z0-9._-]*$");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_kind_accepts_its_shape_and_rejects_others() {
        assert!(RunId::parse("run-1700000000000-a1b2c3").is_ok());
        assert!(RunId::parse("run-1-a1b2c3").is_err());
        assert!(StepId::parse("run-1700000000000-a1b2c3:t1:s2").is_ok());
        assert!(StepId::parse("run-1700000000000-a1b2c3:t1").is_err());
        assert!(ProblemId::parse("P0").is_ok());
        assert!(ProblemId::parse("p0").is_err());
        assert!(AttemptId::parse("P5:a2").is_ok());
        assert!(CaseId::parse("edit_and_verify").is_ok());
        assert!(CaseId::parse("Edit").is_err());
        assert!(HarnessDigest::parse(&format!("sha256:{}", "a".repeat(64))).is_ok());
    }

    #[test]
    fn serde_round_trips_through_the_validator() {
        let id: RunId = serde_json::from_str("\"run-1700000000000-a1b2c3\"").unwrap();
        assert_eq!(
            serde_json::to_string(&id).unwrap(),
            "\"run-1700000000000-a1b2c3\""
        );
        assert!(serde_json::from_str::<RunId>("\"nope\"").is_err());
    }
}
