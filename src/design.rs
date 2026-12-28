//! An owner's choice between the lead's current source and a proposed
//! improvement. Only the worker holds the source archives and preconditions.
use crate::revision::Base;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
pub struct Summary {
    pub id: String,
    pub slug: String,
    pub ids: [String; 2],
    pub files: Vec<String>,
    pub reviewed: bool,
    /// None is undecided. False keeps A, true keeps B.
    pub kept: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Design {
    pub summary: Summary,
    pub base: Base,
}

impl Design {
    pub(crate) fn new(slug: String, base: Base, candidate: String, files: Vec<String>) -> Self {
        Self {
            summary: Summary {
                id: uuid::Uuid::new_v4().to_string(),
                slug,
                ids: [base.id.clone(), candidate],
                files,
                reviewed: false,
                kept: None,
            },
            base,
        }
    }
}
