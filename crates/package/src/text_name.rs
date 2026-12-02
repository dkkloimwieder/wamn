/// Check whether a name uses the package's snake case spelling.
pub fn is_snake_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        && !name.ends_with('_')
        && !name.contains("__")
}

/// Check a dotted field path whose segments can end with an array marker.
pub fn is_contract_path(path: &str) -> bool {
    path.split('.')
        .all(|segment| is_snake_name(segment.strip_suffix("[]").unwrap_or(segment)))
}

macro_rules! text_name {
    ($name:ident, $error:ty, |$value:ident| $validate:block $(, $compare:ident)?) => {
        impl TryFrom<String> for $name {
            type Error = $error;

            fn try_from($value: String) -> Result<Self, Self::Error> {
                $validate
                Ok(Self($value.into_boxed_str()))
            }
        }

        impl std::str::FromStr for $name {
            type Err = $error;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Self::try_from(value.to_owned())
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.0.into()
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str(self.as_str())
            }
        }

        impl $name {
            /// Text for a wire or storage boundary.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        $($crate::text_name::text_name!(@compare $name, $compare);)?
    };
    (@compare $name:ident, text) => {
        impl PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                self.as_str() == other
            }
        }

        impl PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                self.as_str() == *other
            }
        }

        impl PartialEq<$name> for str {
            fn eq(&self, other: &$name) -> bool {
                self == other.as_str()
            }
        }

        impl PartialEq<$name> for &str {
            fn eq(&self, other: &$name) -> bool {
                *self == other.as_str()
            }
        }

        impl PartialEq<String> for $name {
            fn eq(&self, other: &String) -> bool {
                self.as_str() == other.as_str()
            }
        }

        impl PartialEq<$name> for String {
            fn eq(&self, other: &$name) -> bool {
                self.as_str() == other.as_str()
            }
        }
    };
}

pub(crate) use text_name;
