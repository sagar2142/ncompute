//! Asker side of the image catalog (ADR-0017).

use nc_core::DeviceId;
use nc_proto::v1::{self, Channel, Envelope, envelope};
use nc_proto::{read_msg, write_msg};
use nc_transport::{Fabric, priority};
use std::time::Duration;

/// Ask `peer` which of `wants` it can give. Exporting a large image takes a while, so the
/// holder answers at once and marks such images `preparing`; ask again later.
pub async fn image_catalog(
    fabric: &Fabric,
    peer: DeviceId,
    wants: Vec<v1::ImageWant>,
) -> anyhow::Result<Vec<v1::ImageOffer>> {
    let (mut send, mut recv, id) = fabric
        .open(peer, Channel::Artifact, priority::ARTIFACT)
        .await?;
    write_msg(
        &mut send,
        &Envelope {
            request_id: id,
            body: Some(envelope::Body::ImageCatalogQuery(v1::ImageCatalogQuery {
                wants,
            })),
        },
    )
    .await?;
    let reply: Envelope = tokio::time::timeout(Duration::from_secs(15), read_msg(&mut recv))
        .await
        .map_err(|_| anyhow::anyhow!("image catalog: no answer"))??;
    let _ = send.finish();
    match reply.body {
        Some(envelope::Body::ImageCatalog(c)) => Ok(c.offers),
        Some(envelope::Body::Error(e)) => anyhow::bail!("image catalog: {} {}", e.code, e.message),
        _ => anyhow::bail!("image catalog: unexpected reply"),
    }
}
