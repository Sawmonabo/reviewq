//! What an issue tracker provider declares about itself, read without building it.

use crate::providers::ProviderTexts;
use crate::providers::connections::SettingsField;

/// An issue tracker provider's declared values.
#[derive(Debug)]
pub struct IssueTrackerDescriptor {
    /// The provider's ID, unique across every kind of provider, such as `jira`.
    pub id: &'static str,
    pub name: &'static str,
    /// The name core texts and short labels use, as in "Test Jira".
    pub short_name: &'static str,
    pub summary: &'static str,
    /// The logo, as SVG text.
    pub logo: &'static str,
    /// The connection's settings fields, in drawing order.
    pub fields: &'static [SettingsField],
    pub texts: &'static ProviderTexts,
}
