//! Validates that the caller's files are among the names library's reached sources.

use blaze_scope::resolve::Names;

use crate::refusal::SourceFile;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextsError {
    NotRead { path: std::string::String },
    TooManyRows,
}

impl core::fmt::Display for TextsError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::TooManyRows => {
                f.write_str("too many source texts for the front end's u32 file indices")
            }
            Self::NotRead { path } => write!(
                f,
                "the program's file `{path}` was not read by the names library: no `mod` reaches it"
            ),
        }
    }
}

pub struct Texts;

fn plain(path: &str) -> &str {
    let path = path.strip_prefix("./").unwrap_or(path);
    path.strip_prefix('/').unwrap_or(path)
}

impl Texts {
    pub(crate) fn empty() -> Texts {
        Texts
    }

    pub(crate) fn new(names: &Names<'_>, user: &[SourceFile<'_>]) -> Result<Texts, TextsError> {
        let mut total = 0usize;
        for (krate, c) in names.crates().iter().enumerate() {
            total = total
                .checked_add(c.files.len())
                .and_then(|n| {
                    n.checked_add(c.expansions.values().filter(|e| e.made.is_some()).count())
                })
                .ok_or(TextsError::TooManyRows)?;
            if krate == 0 {
                for (index, file) in user.iter().enumerate() {
                    let path = plain(file.path);
                    if user[..index].iter().any(|before| plain(before.path) == path)
                        || !c.files.iter().any(|read| plain(read.shown) == path)
                    {
                        return Err(TextsError::NotRead { path: file.path.into() });
                    }
                }
            }
        }
        u32::try_from(total).map_err(|_| TextsError::TooManyRows)?;
        Ok(Texts)
    }
}
