use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Language {
    #[default]
    English,
    Turkish,
}

impl Language {
    pub(crate) const ALL: [Self; 2] = [Self::English, Self::Turkish];

    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub(crate) const fn tr(self, english: &'static str, turkish: &'static str) -> &'static str {
        match self {
            Self::English => english,
            Self::Turkish => turkish,
        }
    }

    pub(crate) const fn name(self) -> &'static str {
        self.tr("English", "Türkçe")
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Text(pub(crate) &'static str, pub(crate) &'static str);

impl Text {
    pub(crate) const fn get(self, language: Language) -> &'static str {
        language.tr(self.0, self.1)
    }
}
