//! Non-secret settings identities shared by provider and persistence adapters.

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Provider {
    GitLab,
    Jira,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JiraTokenType {
    Scoped,
    Unscoped,
}
