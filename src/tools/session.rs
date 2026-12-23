//! Session tools: attach, take control and detach

use rmcp::model::JsonObject;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::pick::Pick;
use super::results::{Detached, Owner};
use super::{AttachArgs, SessionArgs, arguments, json, poll, short};
use crate::failure::Failure;
use crate::hub::Hub;

pub(super) async fn attach(
    hub: &Hub,
    pick: &Pick<'_>,
    arguments_: JsonObject,
    cancel: &CancellationToken,
) -> Result<Value, Failure> {
    let args: AttachArgs = arguments(arguments_)?;
    let probe = match &args.probe {
        Some(probe) => probe.clone(),
        None => match pick.probe().await? {
            Some(probe) => probe,
            None => return Ok(poll::cancelled()),
        },
    };
    let Some(attached) = hub
        .send_change(cancel, |client| {
            let args = args.clone();
            async move {
                let (probe, target) = (probe.as_str(), args.target.as_deref());
                let (_, result) = if args.semihosting {
                    client
                        .attach_semihosting(
                            probe,
                            target,
                            args.transport,
                            args.under_reset,
                            args.speed_khz,
                        )
                        .await?
                } else {
                    client
                        .attach(
                            probe,
                            target,
                            args.transport,
                            args.under_reset,
                            args.speed_khz,
                        )
                        .await?
                };
                Ok(result)
            }
        })
        .await?
    else {
        return Ok(poll::cancelled());
    };
    hub.hold(attached.status.session_id);
    Ok(if args.detail {
        json(attached)
    } else {
        short::attached(&attached)
    })
}

pub(super) async fn acquire(
    hub: &Hub,
    pick: &Pick<'_>,
    arguments_: JsonObject,
    cancel: &CancellationToken,
) -> Result<Value, Failure> {
    let SessionArgs { session_id } = arguments(arguments_)?;
    pick.guard(session_id)?;
    let Some(owner) = hub
        .send_change(cancel, |client| async move {
            client.session(session_id).acquire_control().await
        })
        .await
        .map_err(|failure| hub.refused(failure, session_id))?
    else {
        return Ok(poll::cancelled());
    };
    hub.hold(session_id);
    Ok(json(Owner::from(owner)))
}

pub(super) async fn detach(
    hub: &Hub,
    pick: &Pick<'_>,
    arguments_: JsonObject,
    cancel: &CancellationToken,
) -> Result<Value, Failure> {
    let SessionArgs { session_id } = arguments(arguments_)?;
    pick.guard(session_id)?;
    let Some(detached) = hub
        .send_change(cancel, |client| async move {
            client.session(session_id).detach().await
        })
        .await
        .map_err(|failure| hub.refused(failure, session_id))?
    else {
        return Ok(poll::cancelled());
    };
    hub.forget(session_id);
    hub.forget_rtt(session_id).await;
    Ok(json(Detached::from(detached)))
}
