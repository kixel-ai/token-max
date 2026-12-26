//! The source that decides a setting, independent of how the report describes it.

use std::fmt;

/// The file that owns a switch whose path the control already carries.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FileOwner {
    /// The original spelling of the file path for display and edits.
    pub path: String,
}

/// Where to change a setting, with any qualification the report shows alongside it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SettingOwner {
    pub(crate) site: Site,
    pub(crate) notes: Vec<Note>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum Site {
    #[default]
    Unknown,
    Key {
        file: FileOwner,
        key: String,
    },
    File(FileOwner),
    Environment(String),
    InstanceEnv {
        file: String,
        id: String,
        variable: String,
    },
    Thread {
        id: String,
        selection: String,
    },
    Inline {
        source: Box<Site>,
        key: String,
    },
    Recorded,
    NoSetting(&'static str),
    // Multiple sources, with the leading setting still identifiable for reporting.
    Composite {
        first: Box<SettingOwner>,
        other: Box<SettingOwner>,
        join: &'static str,
        suffix: &'static str,
    },
    // A list of files with no known setting.
    Unresolved(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Note {
    Default,
    InvalidDefault,
    DocumentedDefault,
    ModelDefault,
    NullModel,
    WithoutFlags,
    RecordedOn(String),
    Capped(i64),
    MaxContext(i64),
    LimitedContext,
    InstanceDefault(String),
}

impl SettingOwner {
    pub(crate) fn new(site: Site) -> Self {
        Self {
            site,
            notes: vec![],
        }
    }

    pub(crate) fn key(file: &str, key: impl Into<String>) -> Self {
        Self::new(Site::Key {
            file: FileOwner { path: file.into() },
            key: key.into(),
        })
    }

    pub(crate) fn file(file: impl Into<String>) -> Self {
        Self::new(Site::File(FileOwner { path: file.into() }))
    }

    pub(crate) fn env(variable: &str) -> Self {
        Self::new(Site::Environment(variable.into()))
    }

    pub(crate) fn instance_env(file: &str, id: &str, variable: &str) -> Self {
        Self::new(Site::InstanceEnv {
            file: file.into(),
            id: id.into(),
            variable: variable.into(),
        })
    }

    pub(crate) fn thread(id: &str, selection: impl Into<String>) -> Self {
        Self::new(Site::Thread {
            id: id.into(),
            selection: selection.into(),
        })
    }

    pub(crate) fn with(mut self, note: Note) -> Self {
        self.notes.push(note);
        self
    }

    pub(crate) fn setting(&self) -> Option<(&str, &str)> {
        match &self.site {
            Site::Key { file, key } => Some((&file.path, key)),
            _ => None,
        }
    }

    pub(crate) fn in_file(&self, file: &str) -> Option<&str> {
        self.setting()
            .filter(|(at, _)| *at == file)
            .map(|(_, key)| key)
    }

    pub(crate) fn variable(&self) -> Option<&str> {
        match &self.site {
            Site::Environment(key) => Some(key),
            _ => None,
        }
    }

    pub(crate) fn recorded(&self) -> bool {
        self.site == Site::Recorded || self.notes.contains(&Note::NullModel)
    }
}

impl fmt::Display for Site {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown => Ok(()),
            Self::Key { file, key } => write!(f, "{}:{key}", file.path),
            Self::File(file) => f.write_str(&file.path),
            Self::Environment(variable) => f.write_str(variable),
            Self::InstanceEnv { file, id, variable } => {
                write!(f, "{file}:providerInstances.{id}.environment.{variable}")
            }
            Self::Thread { id, selection } => write!(f, "T3 instance {id}: thread {selection}"),
            Self::Inline { source, key } => write!(f, "{source}:{key}"),
            Self::Recorded => f.write_str("the latest recorded main-session model"),
            Self::NoSetting(why) => write!(f, "no setting: {why}"),
            Self::Composite {
                first,
                other,
                join,
                suffix,
            } => write!(f, "{first}{join}{other}{suffix}"),
            Self::Unresolved(text) => f.write_str(text),
        }
    }
}

impl fmt::Display for SettingOwner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.site.fmt(f)?;
        for note in &self.notes {
            note.fmt(f)?;
        }
        Ok(())
    }
}

impl fmt::Display for Note {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Note::Default => f.write_str(" (default)"),
            Note::InvalidDefault => f.write_str(" (invalid; default)"),
            Note::DocumentedDefault => f.write_str(" (documented default)"),
            Note::ModelDefault => f.write_str(" (the model's default)"),
            Note::NullModel => f.write_str(" (null, so the latest recorded main-session model)"),
            Note::WithoutFlags => f.write_str(" (off without feature flags)"),
            Note::RecordedOn(model) => write!(f, " (recorded on {model})"),
            Note::Capped(context) => write!(f, " (capped at {context})"),
            Note::MaxContext(context) => {
                write!(f, " (under CLAUDE_CODE_MAX_CONTEXT_TOKENS={context})")
            }
            Note::LimitedContext => f.write_str(" (under CLAUDE_CODE_DISABLE_1M_CONTEXT=1)"),
            Note::InstanceDefault(id) => write!(f, " (instance {id}: default)"),
        }
    }
}

#[cfg(test)]
mod test;
