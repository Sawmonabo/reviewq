//! What a Git hosting provider declares about itself, read without building it.

use reviewq_protocol::ids::provider::IdForm;

use crate::providers::ProviderTexts;
use crate::providers::connections::SettingsField;

/// A Git hosting provider's declared values.
#[derive(Debug)]
pub struct GitHostingDescriptor {
    /// The provider's ID, unique across every kind of provider, such as `gitlab`.
    pub id: &'static str,
    pub name: &'static str,
    /// The name core texts use for the kind, as in "Test GitLab".
    pub short_name: &'static str,
    pub summary: &'static str,
    /// The logo, as SVG text.
    pub logo: &'static str,
    /// The connection's settings fields, in drawing order.
    pub fields: &'static [SettingsField],
    /// What a merge request's web address looks like, as a user types one.
    pub merge_request_link: LinkRule,
    /// The status column of a report the provider's confirmations go in.
    pub report_column: &'static str,
    /// The inbox label for one merge request update and for several.
    pub update_label: (&'static str, &'static str),
    /// Added to a merge request's web address for its changes.
    pub changes_suffix: &'static str,
    /// How an agent types a note ID.
    pub note_id: IdForm,
    /// A user's profile page, resolved against the merge request's address.
    pub profile_link: ProfileLink,
    pub texts: &'static ProviderTexts,
}

/// The shape of a web address: its schemes, and a pattern its path matches.
#[derive(Clone, Copy, Debug)]
pub struct LinkRule {
    pub schemes: &'static [&'static str],
    pub path_pattern: &'static str,
    pub placeholder: &'static str,
}

/// A user's profile path, with `{username}` in it, for a username that matches the pattern.
#[derive(Clone, Copy, Debug)]
pub struct ProfileLink {
    pub path: &'static str,
    pub username_pattern: &'static str,
}
