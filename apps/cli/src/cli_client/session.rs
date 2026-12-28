use crate::manage::ClientAccess;
use anyhow::Result;
use serde::Serialize;
use std::{path::PathBuf, sync::Arc};
use vibeface_client::{Client, ClientKey, Endpoint};

pub struct Profile {
    pub key: Arc<ClientKey>,
    pub endpoint: Endpoint,
    #[allow(dead_code)]
    pub directory: PathBuf,
    pub json: bool,
}

impl Profile {
    pub fn open(access: &ClientAccess) -> Result<Self> {
        let key = Arc::new(access.unlock()?);
        Self::from_key(access, key)
    }

    pub fn open_non_interactive(access: &ClientAccess) -> Result<Self> {
        let key = Arc::new(access.unlock_non_interactive()?);
        Self::from_key(access, key)
    }

    fn from_key(access: &ClientAccess, key: Arc<ClientKey>) -> Result<Self> {
        let endpoint = match access.entry(&key)? {
            Some(entry) => Endpoint::Gateway(entry),
            None => key.remembered_endpoint()?,
        };
        Ok(Self {
            key,
            endpoint,
            directory: access.resolved_client_dir()?,
            json: access.json,
        })
    }

    pub async fn client(&self) -> Result<Client> {
        Client::connect_endpoint(&self.endpoint, &self.key).await
    }

    pub fn print<T: Serialize>(&self, value: &T) -> Result<()> {
        print_value(value, self.json)
    }
}

pub fn print_value<T: Serialize>(value: &T, as_json: bool) -> Result<()> {
    let output = if as_json {
        serde_json::to_string(value)?
    } else {
        serde_json::to_string_pretty(value)?
    };
    println!("{output}");
    Ok(())
}
