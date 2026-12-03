//! The issue tracker providers ReviewQ is built with, and the registry of the ones built.

use std::sync::Arc;

use reviewq_protocol::ids::ProviderId;

use super::descriptor::IssueTrackerDescriptor;
use super::provider::IssueTrackerProvider;
use super::services::IssueTrackerServices;
use crate::{Error, Result};

/// One issue tracker provider as the build lists it: what it declares, and how it is built.
pub struct IssueTrackerRegistration {
    pub descriptor: &'static IssueTrackerDescriptor,
    pub build: fn(IssueTrackerServices) -> Arc<dyn IssueTrackerProvider>,
}

/// The built issue tracker providers, in list order. A clone holds the same providers.
#[derive(Clone)]
pub struct IssueTrackerRegistry {
    providers: Vec<(ProviderId, Arc<dyn IssueTrackerProvider>)>,
}

impl IssueTrackerRegistry {
    /// Builds each registration with `services`. A bad or repeated ID, or texts that name
    /// another provider, is `Internal`: ReviewQ does not start.
    pub fn new(
        registrations: &[IssueTrackerRegistration],
        services: &IssueTrackerServices,
    ) -> Result<Self> {
        let mut providers: Vec<(ProviderId, Arc<dyn IssueTrackerProvider>)> = Vec::new();
        for registration in registrations {
            let descriptor = registration.descriptor;
            let id = ProviderId::new(descriptor.id).map_err(|_| Error::Internal)?;
            if descriptor.texts.provider != descriptor.id
                || providers.iter().any(|(known, _)| *known == id)
            {
                return Err(Error::Internal);
            }
            providers.push((id, (registration.build)(services.clone())));
        }
        Ok(Self { providers })
    }

    /// The provider with this ID; `InvalidRequest` for an ID none has.
    pub fn get(&self, id: &ProviderId) -> Result<&Arc<dyn IssueTrackerProvider>> {
        self.providers
            .iter()
            .find(|(known, _)| known == id)
            .map(|(_, provider)| provider)
            .ok_or(Error::InvalidRequest)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<dyn IssueTrackerProvider>> {
        self.providers.iter().map(|(_, provider)| provider)
    }
}
