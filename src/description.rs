//! A document's description: a short plain-text summary of what the file
//! is about, written by whoever uploads it.
//!
//! [`Description`] is the only way to get a description into the
//! database, so every entry point (HTTP upload and `PATCH`, `/api/v1`
//! upload and description update, the web UI form) applies the
//! same rules: trimmed, not blank, at most [`MAX_DESCRIPTION_CHARS`]
//! characters.

use std::fmt;

pub use mc_rules::MAX_DESCRIPTION_CHARS;
use mc_rules::{DescriptionProblem, Problem};

/// A validated, trimmed description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Description(String);

/// Why a description is unusable; the text is the shared rule's
/// ([`mc_rules::Problem`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DescriptionError {
    Missing,
    Blank,
    /// The trimmed length in characters.
    TooLong(usize),
}

impl DescriptionError {
    /// The same problem in the shared rules' terms.
    pub fn problem(&self) -> Problem {
        match self {
            DescriptionError::Missing => Problem::DescriptionMissing,
            DescriptionError::Blank => Problem::DescriptionBlank,
            DescriptionError::TooLong(chars) => Problem::DescriptionTooLong(*chars),
        }
    }
}

impl fmt::Display for DescriptionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.problem().fmt(f)
    }
}

impl std::error::Error for DescriptionError {}

impl Description {
    /// Trim `raw` and check it.
    pub fn parse(raw: &str) -> Result<Self, DescriptionError> {
        match mc_rules::check_description(raw) {
            Ok(trimmed) => Ok(Self(trimmed.to_owned())),
            Err(DescriptionProblem::Blank) => Err(DescriptionError::Blank),
            Err(DescriptionProblem::TooLong(chars)) => Err(DescriptionError::TooLong(chars)),
        }
    }

    /// Like [`parse`](Self::parse), but a missing value is an error too.
    pub fn required(raw: Option<&str>) -> Result<Self, DescriptionError> {
        Self::parse(raw.ok_or(DescriptionError::Missing)?)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Description {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_description_is_trimmed() {
        let description = Description::parse("  \n Monthly power bill for March.\t ").unwrap();
        assert_eq!(description.as_str(), "Monthly power bill for March.");
    }

    #[test]
    fn a_blank_description_is_rejected() {
        for blank in ["", "   ", "\n\t \r\n"] {
            assert_eq!(
                Description::parse(blank),
                Err(DescriptionError::Blank),
                "{blank:?}"
            );
        }
    }

    #[test]
    fn a_missing_description_is_rejected() {
        assert_eq!(Description::required(None), Err(DescriptionError::Missing));
        assert_eq!(
            Description::required(Some(" ")),
            Err(DescriptionError::Blank)
        );
        assert_eq!(
            Description::required(Some(" a bill ")).unwrap().as_str(),
            "a bill"
        );
    }

    #[test]
    fn the_limit_counts_characters_not_bytes() {
        // 'é' is two bytes in UTF-8: 2000 of them are 4000 bytes but 2000 characters.
        let at_limit = "é".repeat(2000);
        assert_eq!(Description::parse(&at_limit).unwrap().as_str(), at_limit);

        let over = "é".repeat(2001);
        assert_eq!(
            Description::parse(&over),
            Err(DescriptionError::TooLong(2001))
        );
    }

    #[test]
    fn surrounding_whitespace_does_not_count_towards_the_limit() {
        let padded = format!("  {}  ", "a".repeat(2000));
        assert_eq!(Description::parse(&padded).unwrap().as_str().len(), 2000);
    }

    #[test]
    fn errors_name_the_field() {
        for error in [
            DescriptionError::Missing,
            DescriptionError::Blank,
            DescriptionError::TooLong(2001),
        ] {
            assert!(error.to_string().starts_with("description "), "{error}");
        }
        assert_eq!(
            DescriptionError::TooLong(2001).to_string(),
            "description is 2001 characters long; the maximum is 2000"
        );
    }
}
