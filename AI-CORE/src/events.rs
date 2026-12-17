//! Bounded room-message and state subscriptions. File contents are never streamed.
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

/// Maximum number of simultaneous live room-message streams.
pub const MAX_ROOM_EVENT_SUBSCRIBERS: usize = 256;

/// Stream newly decrypted timeline events from the selected authorized room.
/// Reconnect with a fresh timeline snapshot if the bounded receiver reports lag.
pub async fn room_subscribe(api: Arc<Api>, agent: &Agent, req: Request<Incoming>) -> Reply {
    if !agent.permits(&Call::Timeline {}) {
        return error(
            StatusCode::FORBIDDEN,
            "matrix.refresh_timeline permission required",
        );
    }
    if req.headers().contains_key(hyper::header::ORIGIN) {
        return error(StatusCode::UNAUTHORIZED, "origin denied");
    }
    let Ok(slot) = api.room_subscribers.clone().try_acquire_owned() else {
        return error(StatusCode::TOO_MANY_REQUESTS, "subscriber limit");
    };
    if api
        .audit
        .record(&api.root, agent, "matrix.events", "subscribe")
        .await
        .is_err()
    {
        return error(StatusCode::SERVICE_UNAVAILABLE, "audit unavailable");
    }
    let Some(engine) = api.engine.lock().await.clone() else {
        return error(StatusCode::CONFLICT, "create an engine first");
    };
    let Ok(mut updates) = engine.subscribe_matrix_notifications().await else {
        return error(StatusCode::CONFLICT, "select an active Matrix room first");
    };
    let (tx, rx) = mpsc::channel::<String>(16);
    let stream =
        ReceiverStream::new(rx).map(|data| Ok::<_, Infallible>(Frame::data(Bytes::from(data))));
    let reply = Response::builder()
        .header("content-type", "text/event-stream")
        .header("cache-control", "no-store")
        .header("x-accel-buffering", "no")
        .body(BodyExt::boxed(StreamBody::new(stream)))
        .unwrap();
    tokio::spawn(async move {
        let _slot = slot;
        // Keep idle streams observable. Without an application-level frame, a
        // half-open loopback connection can remain undetected until the next
        // Matrix message arrives.
        let mut keepalive = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(15),
            Duration::from_secs(15),
        );
        keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = tx.closed() => break,
                _ = keepalive.tick() => {
                    if tx.send(": keepalive\n\n".into()).await.is_err() { break; }
                }
                event = updates.recv() => match event {
                    Ok(message) => {
                        if message.resync {
                            let _ = tx.send("event: resync\ndata: {\"reason\":\"matrix_update_lagged\"}\n\n".into()).await;
                            break;
                        }
                        let data = serde_json::json!({
                            "event_id": message.event_id,
                            "sender": message.sender,
                            "body": message.body,
                            "file": message.file,
                        });
                        let frame = format!("id: {}\nevent: matrix_message\ndata: {}\n\n",
                            data["event_id"].as_str().unwrap_or_default(), data);
                        if tx.send(frame).await.is_err() { break; }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let _ = tx.send("event: resync\ndata: {\"reason\":\"subscriber_lagged\"}\n\n".into()).await;
                        break;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    });
    reply
}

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
