//! One text form per value list: the stored and wire text of each value, written once on the
//! variant, and the error a text outside the list gives.

use std::fmt::{self, Display, Formatter};

/// Makes a closed value list: the enum, `ALL`, `as_str`, `Display`, `FromStr` failing with
/// `UnknownValue`, `Serialize` and `Deserialize` through the same text, and `JsonSchema` as a
/// string list described by the list's doc comment. Doc comments on variants stay Rust docs.
#[macro_export]
macro_rules! labelled {
    (
        $(#[doc = $doc:literal])*
        $name:ident { $($(#[doc = $variant_doc:literal])* $variant:ident => $label:literal),+ $(,)? }
    ) => {
        $(#[doc = $doc])*
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        pub enum $name {
            $($(#[doc = $variant_doc])* $variant),+
        }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            /// The text stored in SQLite and sent on the wire.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $label),+
                }
            }
        }

        impl ::std::fmt::Display for $name {
            fn fmt(&self, output: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                output.write_str(self.as_str())
            }
        }

        impl ::std::str::FromStr for $name {
            type Err = $crate::labelled::UnknownValue;

            fn from_str(label: &str) -> ::std::result::Result<Self, Self::Err> {
                match label {
                    $($label => Ok(Self::$variant),)+
                    _ => Err($crate::labelled::UnknownValue),
                }
            }
        }

        impl $crate::labelled::__private::serde::Serialize for $name {
            fn serialize<S>(&self, serializer: S) -> ::std::result::Result<S::Ok, S::Error>
            where
                S: $crate::labelled::__private::serde::Serializer,
            {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> $crate::labelled::__private::serde::Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> ::std::result::Result<Self, D::Error>
            where
                D: $crate::labelled::__private::serde::Deserializer<'de>,
            {
                $crate::labelled::__private::deserialize_label(deserializer, Self::ALL, Self::as_str)
            }
        }

        impl $crate::labelled::__private::schemars::JsonSchema for $name {
            fn schema_name() -> ::std::borrow::Cow<'static, str> {
                ::std::borrow::Cow::Borrowed(stringify!($name))
            }

            fn schema_id() -> ::std::borrow::Cow<'static, str> {
                ::std::borrow::Cow::Borrowed(concat!(module_path!(), "::", stringify!($name)))
            }

            fn json_schema(
                _: &mut $crate::labelled::__private::schemars::SchemaGenerator,
            ) -> $crate::labelled::__private::schemars::Schema {
                $crate::labelled::__private::string_list(&[$($label),+], &[$($doc),*])
            }
        }
    };
}

/// A text that names no value of the list it was read as.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UnknownValue;

impl Display for UnknownValue {
    fn fmt(&self, output: &mut Formatter<'_>) -> fmt::Result {
        output.write_str("The value is not one of the list's values.")
    }
}

impl std::error::Error for UnknownValue {}

/// What the macro's expansion names, so a crate that uses it needs neither Serde nor schemars.
#[doc(hidden)]
pub mod __private {
    pub use schemars;
    pub use serde;

    use serde::de::{self, Deserializer};
    use serde_json::{Value, json};

    /// Reads one of `values` by its text.
    pub fn deserialize_label<'de, D, T>(
        deserializer: D,
        values: &'static [T],
        text: fn(T) -> &'static str,
    ) -> Result<T, D::Error>
    where
        D: Deserializer<'de>,
        T: Copy,
    {
        let label = <Box<str> as serde::Deserialize>::deserialize(deserializer)?;
        values
            .iter()
            .copied()
            .find(|value| text(*value) == &*label)
            .ok_or_else(|| de::Error::custom("unknown value"))
    }

    /// A string schema that lists `labels`, described as schemars describes a type from its
    /// doc comment: each line without its first space, joined by line breaks and trimmed.
    pub fn string_list(labels: &[&str], doc: &[&str]) -> schemars::Schema {
        let mut schema = json!({ "type": "string", "enum": labels });
        let description = doc
            .iter()
            .map(|line| line.strip_prefix(' ').unwrap_or(line))
            .collect::<Vec<_>>()
            .join("\n");
        let description = description.trim_ascii();
        if !description.is_empty()
            && let Value::Object(object) = &mut schema
        {
            object.insert("description".into(), json!(description));
        }
        schemars::Schema::try_from(schema).expect("an object is a schema")
    }
}
