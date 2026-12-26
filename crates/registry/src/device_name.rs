//! Validated names of edge devices.

use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};

/// A lowercase edge device slug of at most 40 bytes, with isolated hyphens.
/// The platform reserves `wamn` and `wamn-*`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DeviceName(Box<str>);

/// An edge device name refused by the registry slug or reservation rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseDeviceNameError;

impl fmt::Display for ParseDeviceNameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(
            "expected a lowercase edge device slug of 1 to 40 bytes with isolated hyphens and a nonreserved name",
        )
    }
}

impl std::error::Error for ParseDeviceNameError {}

impl TryFrom<String> for DeviceName {
    type Error = ParseDeviceNameError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if crate::identifiers::api_service_name_is_valid(&value) {
            Ok(Self(value.into_boxed_str()))
        } else {
            Err(ParseDeviceNameError)
        }
    }
}

impl FromStr for DeviceName {
    type Err = ParseDeviceNameError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::try_from(value.to_owned())
    }
}

impl DeviceName {
    /// Borrow the wire spelling at a text boundary.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DeviceName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl From<DeviceName> for String {
    fn from(value: DeviceName) -> Self {
        value.0.into()
    }
}

impl AsRef<str> for DeviceName {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}
