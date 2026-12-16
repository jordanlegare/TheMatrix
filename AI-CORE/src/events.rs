//! Bounded, read-only snapshot subscriptions. No chat or file contents.
use crate::{Api, Reply, agent::Agent, error, tools::Call};
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, StreamBody};
use hyper::{
    Request, Response, StatusCode,
    body::{Bytes, Frame, Incoming},
};
use hyper_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};
use serde_json::{Value, json};
use std::{convert::Infallible, sync::Arc, time::Duration};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

async fn sample(api: &Api, transfers: bool) -> Value {
    let Some(engine) = api.engine.lock().await.clone() else {
        return json!({"engine":null});
    };
    let mut data = json!({"engine":engine.status()});
    if let Ok(network) = engine.network().await {
        data["network"] = json!(network.snapshot().ok());
        if transfers {
            data["transfers"] = json!(network.local_transfers(String::new()).ok());
        }
    }
    data
}

pub async fn subscribe(
    api: Arc<Api>,
    agent: &Agent,
    mut req: Request<Incoming>,
    ws: bool,
) -> Reply {
    if !agent.permits(&Call::Status {}) {
        return error(StatusCode::FORBIDDEN, "status permission required");
    }
    let Ok(slot) = api.subscribers.clone().try_acquire_owned() else {
        return error(StatusCode::TOO_MANY_REQUESTS, "subscriber limit");
    };
    if api
        .audit
        .record(&api.root, agent, "events", "subscribe")
        .await
        .is_err()
    {
        return error(StatusCode::SERVICE_UNAVAILABLE, "audit unavailable");
    }
    let transfers = agent.permits(&Call::Transfers {
        after: String::new(),
    });
    let (tx, rx) = mpsc::channel::<String>(2);
    let reply = if ws {
        let config = WebSocketConfig::default()
            .max_message_size(Some(4096))
            .max_frame_size(Some(4096));
        if !hyper_tungstenite::is_upgrade_request(&req) {
            return error(StatusCode::BAD_REQUEST, "WebSocket upgrade required");
        }
        let Ok((response, upgrade)) = hyper_tungstenite::upgrade(&mut req, Some(config)) else {
            return error(StatusCode::BAD_REQUEST, "invalid WebSocket upgrade");
        };
        tokio::spawn(async move {
            let mut rx = rx;
            let Ok(mut socket) = upgrade.await else {
                return;
            };
            loop {
                tokio::select! {
                    frame=rx.recv()=>{
                        let Some(frame)=frame else{break};
                        if !matches!(tokio::time::timeout(Duration::from_secs(5),socket.send(Message::text(frame))).await,Ok(Ok(()))){break;}
                    }
                    msg=socket.next()=>match msg{
                        Some(Ok(Message::Ping(_)|Message::Pong(_)))=>{},
                        _=>break
                    }
                }
            }
        });
        response.map(|body| body.boxed())
    } else {
        let stream = ReceiverStream::new(rx).map(|data| {
            Ok::<_, Infallible>(Frame::data(Bytes::from(format!(
                "event: snapshot\ndata: {data}\n\n"
            ))))
        });
        Response::builder()
            .header("content-type", "text/event-stream")
            .header("cache-control", "no-store")
            .body(BodyExt::boxed(StreamBody::new(stream)))
            .unwrap()
    };
    tokio::spawn(async move {
        let _slot = slot;
        let mut interval = tokio::time::interval(Duration::from_secs(2));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {_=tx.closed()=>break,_=interval.tick()=>{}}
            let Ok(data) =
                tokio::time::timeout(Duration::from_secs(4), sample(&api, transfers)).await
            else {
                break;
            };
            if tx.try_send(data.to_string()).is_err() {
                break;
            }
        }
    });
    reply
}
