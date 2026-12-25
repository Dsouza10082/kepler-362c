use std::fmt;

macro_rules! define_codes {
    ($($variant:ident => $wire:literal,)*) => {
        /// A stable TacDB error code reported by the bridge.
        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        #[non_exhaustive]
        pub enum Code {
            $($variant,)*
            /// A code outside this SDK's inventory, preserved verbatim.
            Unknown(String),
        }

        impl Code {
            /// The exact spelling used by the bridge.
            pub fn as_str(&self) -> &str {
                match self {
                    $(Self::$variant => $wire,)*
                    Self::Unknown(code) => code,
                }
            }
        }

        impl From<&str> for Code {
            fn from(code: &str) -> Self {
                match code {
                    $($wire => Self::$variant,)*
                    _ => Self::Unknown(code.to_owned()),
                }
            }
        }
    };
}

include!("code_generated.rs");

impl fmt::Display for Code {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}
