//! The Git hosting providers ReviewQ is built with, and the registry of the ones built.

use std::sync::Arc;

use reviewq_protocol::ids::ProviderId;

use super::descriptor::GitHostingDescriptor;
use super::provider::GitHostingProvider;
use super::services::GitHostingServices;
use crate::{Error, Result};

/// One Git hosting provider as the build lists it: what it declares, and how it is built.
pub struct GitHostingRegistration {
    pub descriptor: &'static GitHostingDescriptor,
    pub build: fn(GitHostingServices) -> Arc<dyn GitHostingProvider>,
}

/// The built Git hosting providers, in list order. A clone holds the same providers.
#[derive(Clone)]
pub struct GitHostingRegistry {
    providers: Vec<(ProviderId, Arc<dyn GitHostingProvider>)>,
}

impl GitHostingRegistry {
    /// Builds each registration with `services`. A bad or repeated ID, or texts that name
    /// another provider, is `Internal`: ReviewQ does not start.
    pub fn new(
        registrations: &[GitHostingRegistration],
        services: &GitHostingServices,
    ) -> Result<Self> {
        let mut providers: Vec<(ProviderId, Arc<dyn GitHostingProvider>)> = Vec::new();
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
    pub fn get(&self, id: &ProviderId) -> Result<&Arc<dyn GitHostingProvider>> {
        self.providers
            .iter()
            .find(|(known, _)| known == id)
            .map(|(_, provider)| provider)
            .ok_or(Error::InvalidRequest)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<dyn GitHostingProvider>> {
        self.providers.iter().map(|(_, provider)| provider)
    }
}
