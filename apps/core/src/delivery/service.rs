#![allow(clippy::disallowed_methods)] // TODO: migrate remaining Mutex::lock call sites to vibeface_protocol::lock

use super::{
    Delivery,
    types::{MAX_CONTROL_BYTES, ServiceRequest},
};
use crate::{net, runtime::Runtime};
use anyhow::{Context, Result, ensure};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use serde::Serialize;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use vibeface_secure::Channel;

const CONTEXT: &[u8] = b"vibeface:service:v1";

async fn write_packet(send: &mut SendStream, bytes: &[u8], limit: usize) -> Result<()> {
    ensure!(bytes.len() <= limit, "service frame exceeds limit");
    send.write_all(&(bytes.len() as u32).to_be_bytes()).await?;
    send.write_all(bytes).await?;
    Ok(())
}
async fn read_packet(recv: &mut RecvStream, limit: usize) -> Result<Vec<u8>> {
    let mut header = [0u8; 4];
    recv.read_exact(&mut header).await?;
    let length = u32::from_be_bytes(header) as usize;
    ensure!(length > 0 && length <= limit, "service frame exceeds limit");
    let mut body = vec![0; length];
    recv.read_exact(&mut body).await?;
    Ok(body)
}
async fn write_control(
    send: &mut SendStream,
    channel: &mut Channel,
    value: &impl Serialize,
) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    ensure!(
        bytes.len() <= MAX_CONTROL_BYTES,
        "service control message exceeds limit"
    );
    for record in channel.seal_message(&bytes)? {
        write_packet(send, &record, MAX_CONTROL_BYTES + 1024).await?;
    }
    Ok(())
}
async fn read_control(recv: &mut RecvStream, channel: &mut Channel) -> Result<Vec<u8>> {
    let record = read_packet(recv, MAX_CONTROL_BYTES + 1024).await?;
    let value = channel
        .open_record(&record)?
        .context("service message must fit one record")?;
    ensure!(
        value.len() <= MAX_CONTROL_BYTES,
        "service control message exceeds limit"
    );
    Ok(value)
}
pub(super) async fn request(node: &Runtime, peer: &str, request: &ServiceRequest) -> Result<Value> {
    let connection = node.net()?.connect_once(peer, net::SERVICE).await?;
    let outcome = tokio::time::timeout(Duration::from_secs(120), async {
        let (mut send, mut recv) = connection.open_bi().await?;
        let mut handshake = node
            .identity
            .handshake(true, Some(peer.to_owned()), CONTEXT)?;
        write_packet(&mut send, &handshake.write(&[])?, 4096).await?;
        ensure!(
            handshake
                .read(&read_packet(&mut recv, 4096).await?)?
                .is_empty(),
            "unexpected service handshake payload"
        );
        write_packet(&mut send, &handshake.write(&[])?, 4096).await?;
        let mut channel = handshake.finish()?;
        write_control(&mut send, &mut channel, request).await?;
        send.finish()?;
        let response: Value =
            serde_json::from_slice(&read_control(&mut recv, &mut channel).await?)?;
        if let Some(error) = response.get("error").and_then(Value::as_str) {
            anyhow::bail!("{error}");
        }
        response
            .get("result")
            .cloned()
            .context("invalid service response")
    })
    .await;
    connection.close(0u32.into(), b"service request completed");
    outcome.context("service outcome is unknown; reconcile before retrying")?
}

impl Delivery {
    pub(crate) async fn serve(&self, node: Arc<Runtime>, connection: Connection) -> Result<()> {
        ensure!(self.config().enabled, "object delivery service is disabled");
        let _global = self
            .service_slots
            .try_acquire()
            .context("service connection budget exhausted")?;
        let remote = net::device_id(&connection.remote_id());
        let peer_slots = {
            let mut slots = self.peer_slots.lock().expect("service peer slots");
            slots.retain(|_, slot| slot.strong_count() > 0);
            match slots.get(&remote).and_then(std::sync::Weak::upgrade) {
                Some(slot) => slot,
                None => {
                    let slot = Arc::new(tokio::sync::Semaphore::new(2));
                    slots.insert(remote.clone(), Arc::downgrade(&slot));
                    slot
                }
            }
        };
        let _peer = peer_slots
            .try_acquire()
            .context("peer service budget exhausted")?;
        let result = async {
            let (mut send, mut recv) =
                tokio::time::timeout(Duration::from_secs(5), connection.accept_bi())
                    .await
                    .context("service first stream deadline exceeded")??;
            let mut channel = tokio::time::timeout(Duration::from_secs(5), async {
                let mut handshake =
                    node.identity
                        .handshake(false, Some(remote.clone()), CONTEXT)?;
                ensure!(
                    handshake
                        .read(&read_packet(&mut recv, 4096).await?)?
                        .is_empty(),
                    "unexpected service handshake payload"
                );
                write_packet(&mut send, &handshake.write(&[])?, 4096).await?;
                ensure!(
                    handshake
                        .read(&read_packet(&mut recv, 4096).await?)?
                        .is_empty(),
                    "unexpected service handshake payload"
                );
                Ok::<Channel, anyhow::Error>(handshake.finish()?)
            })
            .await
            .context("service handshake deadline exceeded")??;
            let value = tokio::time::timeout(
                Duration::from_secs(5),
                read_control(&mut recv, &mut channel),
            )
            .await
            .context("service request deadline exceeded")??;
            let response = match serde_json::from_slice::<ServiceRequest>(&value) {
                Ok(request) => match tokio::time::timeout(
                    Duration::from_secs(120),
                    self.handle_service(&node, &remote, request),
                )
                .await
                .context("service operation outcome requires reconciliation")?
                {
                    Ok(result) => json!({"result":result}),
                    Err(error) => json!({"error":error.to_string()}),
                },
                Err(_) => json!({"error":"invalid delivery service request"}),
            };
            tokio::time::timeout(Duration::from_secs(5), async {
                write_control(&mut send, &mut channel, &response).await?;
                send.finish()?;
                let _ = send.stopped().await;
                Ok::<_, anyhow::Error>(())
            })
            .await
            .context("service response deadline exceeded")??;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        connection.close(
            if result.is_ok() { 0u32 } else { 1u32 }.into(),
            b"service request finished",
        );
        result
    }
}
