//! One declaration drives strict JSON decoding, tool discovery and permissions.
use crate::{Api, Reply, error, respond};
use hyper::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thematrix_ffi::{
    EngineError, engine_api_version,
    matrix::MatrixAction,
    network::{NetworkError, network_api_version},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Access {
    Read,
    Write,
    Admin,
}

macro_rules! tools {
    ($($variant:ident $name:literal $access:ident { $($field:ident : $ty:ty = $value:expr),* })*) => {
        #[derive(Deserialize,Serialize)]
        #[serde(tag="tool",deny_unknown_fields)]
        pub enum Call {
            $(#[serde(rename=$name)] $variant { $($field:$ty),* },)*
        }

        impl Call {
            fn access(&self)->Access {
                match self {$(Self::$variant{..}=>Access::$access,)*}
            }
        }

        pub fn examples(api:&Api)->Value {
            let mut calls = vec![$(Call::$variant { $($field:$value),* }),*];
            calls.retain(|call|call.access()<=api.access);
            json!({"method":"POST","path":"/v1/call","examples":calls})
        }
    }
}

tools! {
    EngineVersion "engine_api_version" Read {}
    NetworkVersion "network_api_version" Read {}
    New "new" Admin {}
    Unlock "unlock_identity" Admin {}
    Configure "configure_relay_only" Admin {enabled:bool=false}
    Verified "verified_download" Read {transfer_id:String=id()}
    Network "network" Read {}
    Resume "resume" Admin {}
    Suspend "suspend" Admin {}
    Shutdown "shutdown" Admin {}
    Status "status" Read {}
    Wait "wait_for_change" Read {revision:u64=0}

    Recipients "remote_recipients" Read {offset:u32=0}
    Peers "connected_peers" Read {offset:u32=0}
    Routes "last_discovery_route_count" Read {}
    Snapshot "snapshot" Read {}
    Refresh "refresh" Read {}
    Catalogue "catalogue" Read {offset:u32=0}
    Ids "transfer_ids" Read {offset:u32=0}
    Seed "seed" Read {transfer_id:String=id()}
    Download "download" Write {transfer_id:String=id(),digest:String="<seed.sha256>".into(),provider:String="<seed.providers[i]>".into()}
    Discover "discover" Read {transfer_id:String=id(),digest:String="<seed.sha256>".into()}
    Providers "providers" Read {transfer_id:String=id()}
    Seeding "seeding" Read {transfer_id:String=id()}
    Cancel "cancel" Write {transfer_id:String=id()}
    StopSeeding "stop_seeding" Write {transfer_id:String=id()}
    Transfers "local_transfers" Read {after:String=String::new()}
    Transfer "local_transfer" Read {transfer_id:String=id()}
    Progress "progress" Read {transfer_id:String=id()}
    PeerState "peer_state" Read {peer_id:String="<peer_id>".into()}
    Blocked "blocked_peers" Read {offset:u32=0}
    Block "set_blocked" Admin {peer_id:String="<peer_id>".into(),blocked:bool=true}

    Connect "matrix.connect" Admin {}
    CreateRoom "matrix.create_room" Admin {}
    JoinRoom "matrix.join_room" Admin {room_id:String="<room_id>".into()}
    RestoreRoom "matrix.restore_room" Admin {hint:String="<room_hint>".into()}
    Room "matrix.snapshot" Read {}
    Timeline "matrix.refresh_timeline" Read {}
    Send "matrix.send" Write {body:String="<message>".into()}
    Authorize "matrix.authorize" Admin {user_id:String="<user_id>".into()}
    Invite "matrix.invite" Admin {user_id:String="<user_id>".into()}
    AutoDownload "matrix.auto_download" Admin {enabled:bool=false}
    Share "matrix.share" Admin {room_id:String="<room_id>".into(),filename:String="<staged_leaf>".into(),size:u64=0}
    Export "matrix.export_roster" Admin {}
    Import "matrix.invite_roster" Admin {contents:String="<reviewed_roster>".into()}
    Bootstrap "matrix.bootstrap" Admin {address:String="<multiaddress>".into()}
    Relay "matrix.relay_only" Admin {enabled:bool=false}
    Server "matrix.relay_server" Admin {enabled:bool=false}
    Offline "matrix.go_offline" Admin {}
    Quit "matrix.quit_room" Admin {room_id:String="<room_id>".into()}
}

fn id() -> String {
    "<transfer_id>".into()
}

struct Failure(StatusCode, &'static str);

impl From<EngineError> for Failure {
    fn from(e: EngineError) -> Self {
        match e {
            EngineError::Busy => Self(StatusCode::TOO_MANY_REQUESTS, "engine busy"),
            EngineError::InvalidOptions => Self(StatusCode::BAD_REQUEST, "invalid argument"),
            EngineError::MatrixRejected => Self(StatusCode::CONFLICT, "Matrix action rejected"),
            _ => Self(StatusCode::SERVICE_UNAVAILABLE, "engine unavailable"),
        }
    }
}

impl From<NetworkError> for Failure {
    fn from(e: NetworkError) -> Self {
        match e {
            NetworkError::UnknownSeed => Self(StatusCode::CONFLICT, "stale or unknown offer"),
            NetworkError::Rejected => Self(StatusCode::CONFLICT, "network request rejected"),
            NetworkError::Busy => Self(StatusCode::TOO_MANY_REQUESTS, "network busy"),
            NetworkError::Stopped => Self(StatusCode::SERVICE_UNAVAILABLE, "worker stopped"),
        }
    }
}

pub async fn execute(api: &Api, call: Call) -> Reply {
    if call.access() > api.access {
        return error(StatusCode::FORBIDDEN, "tool disabled");
    }
    match invoke(api, call).await {
        Ok(data) => respond(StatusCode::OK, data),
        Err(Failure(code, msg)) => error(code, msg),
    }
}

async fn invoke(api: &Api, call: Call) -> Result<Value, Failure> {
    use Call::*;
    use MatrixAction as M;
    let call = match call {
        EngineVersion {} => return Ok(json!(engine_api_version())),
        NetworkVersion {} => return Ok(json!(network_api_version())),
        New {} => return Ok(json!(api.create().await?.status())),
        Shutdown {} => {
            api.shutdown().await?;
            return Ok(json!({"closed":true}));
        }
        other => other,
    };
    // Do not hold the slot lock while long-polling or issuing SDK commands.
    let engine = api
        .engine
        .lock()
        .await
        .clone()
        .ok_or(Failure(StatusCode::CONFLICT, "create an engine first"))?;
    let missing = Failure(StatusCode::CONFLICT, "operator credentials unavailable");
    let ok = json!({"ok":true});
    let action = match call {
        Status {} => {
            let state = engine.status();
            let network = if state.phase == thematrix_ffi::EnginePhase::Running {
                Some(engine.network().await?.snapshot()?)
            } else {
                None
            };
            return Ok(
                json!({"service":"AI-CORE","engine_api":engine_api_version(),
                "network_api":network_api_version(),"engine":state,"network":network}),
            );
        }
        Unlock {} => {
            engine
                .unlock_identity(crate::profile_key(&api.bearer).map_err(|_| missing)?)
                .await?;
            return Ok(ok);
        }
        Configure { enabled } => {
            engine.configure_relay_only(enabled).await?;
            return Ok(ok);
        }
        Resume {} => return Ok(json!(engine.resume().await?)),
        Suspend {} => {
            engine.suspend().await?;
            return Ok(ok);
        }
        Wait { revision } => {
            let event = tokio::time::timeout(
                std::time::Duration::from_secs(25),
                engine.wait_for_change(revision),
            )
            .await;
            return Ok(match event {
                Ok(status) => json!(status?),
                Err(_) => Value::Null,
            });
        }
        Verified { transfer_id } => {
            return Ok(json!({"filename":engine.verified_download(transfer_id).await?}));
        }
        Connect {} => crate::connect_action().map_err(|_| missing)?,
        CreateRoom {} => M::CreateRoom,
        JoinRoom { room_id } => M::JoinRoom { room_id },
        RestoreRoom { hint } => M::RestoreRoom { hint },
        Room {} => M::Snapshot,
        Timeline {} => M::RefreshTimeline,
        Send { body } => M::Send { body },
        Authorize { user_id } => M::Authorize { user_id },
        Invite { user_id } => M::Invite { user_id },
        AutoDownload { enabled } => M::AutoDownload { enabled },
        Share {
            room_id,
            filename,
            size,
        } => M::Share {
            room_id,
            filename,
            size,
        },
        Export {} => M::ExportRoster,
        Import { contents } => M::InviteRoster { contents },
        Bootstrap { address } => M::Bootstrap { address },
        Relay { enabled } => M::RelayOnly { enabled },
        Server { enabled } => M::RelayServer { enabled },
        Offline {} => M::GoOffline,
        Quit { room_id } => M::QuitRoom { room_id },
        other => {
            // Network handles are generation-specific. Always acquire a fresh one.
            let n = engine.network().await?;
            return Ok(match other {
                Network {} | Snapshot {} => json!(n.snapshot()?),
                Peers { offset } => json!(n.connected_peers(offset)?),
                Recipients { offset } => json!(n.remote_recipients(offset)?),
                Routes {} => json!(n.last_discovery_route_count()?),
                Refresh {} => {
                    n.refresh().await?;
                    ok
                }
                Catalogue { offset } => json!(n.catalogue(offset)?),
                Ids { offset } => json!(n.transfer_ids(offset)?),
                Seed { transfer_id } => json!(n.seed(transfer_id)?),
                Download {
                    transfer_id,
                    digest,
                    provider,
                } => {
                    n.download(transfer_id, digest, provider).await?;
                    json!({"queued":true})
                }
                Discover {
                    transfer_id,
                    digest,
                } => {
                    n.discover(transfer_id, digest).await?;
                    ok
                }
                Providers { transfer_id } => json!(n.providers(transfer_id)?),
                Seeding { transfer_id } => json!(n.seeding(transfer_id)?),
                Cancel { transfer_id } => json!(n.cancel(transfer_id).await?),
                StopSeeding { transfer_id } => json!(n.stop_seeding(transfer_id).await?),
                Transfers { after } => json!(n.local_transfers(after)?),
                Transfer { transfer_id } => json!(n.local_transfer(transfer_id)?),
                Progress { transfer_id } => json!(n.progress(transfer_id)?),
                PeerState { peer_id } => json!(n.peer_state(peer_id)?),
                Blocked { offset } => json!(n.blocked_peers(offset)?),
                Block { peer_id, blocked } => {
                    n.set_blocked(peer_id, blocked).await?;
                    ok
                }
                _ => return Err(Failure(StatusCode::BAD_REQUEST, "unknown tool")),
            });
        }
    };
    Ok(json!(engine.matrix_command(action).await?))
}
