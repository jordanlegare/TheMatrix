//! Derive discovery, MCP and OpenAPI contracts from the same typed examples.
use crate::{
    agent::Agent,
    tools::{self, Access, Call},
};
use serde_json::{Value, json};

pub fn visible(agent: &Agent) -> impl Iterator<Item = Call> + '_ {
    tools::all().into_iter().filter(|c| agent.permits(c))
}

fn field(name: &str, example: &Value) -> Value {
    let description = match name {
        "offset" => {
            "Zero-based page offset. Start at 0 and advance by the returned count (up to 64)."
        }
        "revision" => "Most recent engine revision from status or wait_for_change.",
        "after" => "Exclusive transfer ID cursor. Start with the empty string.",
        "transfer_id" => "Exact ID from catalogue, transfer_ids or local_transfers.",
        "provider" => "One current peer ID from seed.providers.",
        "digest" => "Exact SHA-256 hex from seed.sha256 for this transfer.",
        "peer_id" => "libp2p peer ID from connected_peers or blocked_peers.",
        "room_id" => "Exact Matrix room ID. Only join_room also accepts an alias.",
        "hint" => "Lowercase SHA-256 hex over UTF-8 account ID, one zero byte and UTF-8 room ID.",
        "user_id" => "Full Matrix user ID such as @alice:example.org.",
        "body" => "Nonblank chat text, at most 16384 UTF-8 bytes.",
        "address" => "Approved libp2p multiaddress, at most 2048 bytes.",
        "filename" => "Leaf filename staged in data/outgoing. Never pass a path.",
        "size" => "Exact byte length of the staged file.",
        "contents" => "Reviewed v1 participant roster, at most 256 KiB.",
        "enabled" => "True enables this setting. False disables it.",
        "blocked" => "True blocks this peer. False removes the local block.",
        _ => "SDK argument",
    };
    let mut s = match example {
        Value::Bool(_) => json!({"type":"boolean"}),
        Value::Number(_) => {
            json!({"type":"integer","minimum":0,"maximum":if name=="offset"{u32::MAX as u64}else{u64::MAX}})
        }
        _ => json!({"type":"string"}),
    };
    s["description"] = json!(description);
    s
}

pub fn schema(call: &Call, tagged: bool) -> Value {
    let mut properties = json!({});
    let mut required = Vec::new();
    let example = json!(call);
    for (k, v) in example.as_object().unwrap() {
        if k == "tool" {
            if !tagged {
                continue;
            }
            properties[k] = json!({"type":"string","const":v});
        } else {
            properties[k] = field(k, v);
        }
        required.push(k);
    }
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}

pub fn mcp_tool(c: &Call) -> Value {
    let read = c.access() == Access::Read && !matches!(c, Call::Refresh {} | Call::Discover { .. });
    json!({"name":c.name(),"description":c.description(),"inputSchema":schema(c,false),
        "annotations":{"readOnlyHint":read,"destructiveHint":c.access()!=Access::Read,"idempotentHint":read,"openWorldHint":true}})
}

pub fn discovery(agent: &Agent) -> Value {
    let calls: Vec<_> = visible(agent).collect();
    let tools:Vec<_>=calls.iter().map(|c|json!({"name":c.name(),"access":c.access(),"description":c.description(),"inputSchema":schema(c,false)})).collect();
    json!({"method":"POST","path":"/v1/call","examples":calls,"tools":tools})
}

fn operation(id: &str, desc: &str, body: Option<Value>) -> Value {
    let mut op = json!({"operationId":id,"description":desc,"responses":{
        "200":{"description":"SDK result","content":{"application/json":{"schema":{}}}},
        "default":{"description":"Request failed","content":{"application/json":{"schema":{"$ref":"#/components/schemas/Error"}}}}
    }});
    if let Some(schema) = body {
        op["requestBody"] =
            json!({"required":true,"content":{"application/json":{"schema":schema}}});
    }
    op
}

pub fn openapi(agent: &Agent) -> Value {
    let mut paths = json!({});
    let mut variants = Vec::new();
    for c in visible(agent) {
        let id = c.name().replace('.', "_");
        paths[format!("/v1/tools/{}", c.name())] =
            json!({"post":operation(&id,c.description(),Some(schema(&c,false)))});
        variants.push(schema(&c, true));
    }
    for (path, id, desc) in [
        (
            "/v1/tools",
            "list_tools",
            "Discover allowed tools and examples.",
        ),
        (
            "/v1/capabilities",
            "capabilities",
            "Inspect agent permissions and transports.",
        ),
        ("/v1/jobs", "list_jobs", "List this agent's retained jobs."),
    ] {
        paths[path]["get"] = operation(id, desc, None);
    }
    let tagged = json!({"oneOf":variants});
    paths["/v1/call"]["post"] = operation(
        "call_tool",
        "Execute one allowed SDK tool.",
        Some(tagged.clone()),
    );
    let mut submit = operation(
        "submit_job",
        "Queue one tool call for asynchronous execution.",
        Some(tagged),
    );
    submit["parameters"] = json!([{"name":"X-AI-Core-Task","in":"header","required":false,"schema":{"type":"string","pattern":"^[A-Za-z0-9_-]{1,64}$"},"description":"Optional shared task key. While retained, duplicate submissions for the same tool return 409."}]);
    submit["responses"]["202"] = json!({"description":"Job accepted. Poll the returned ID."});
    paths["/v1/jobs"]["post"] = submit;
    for (method, id, desc) in [
        ("get", "get_job", "Poll one of your jobs."),
        (
            "delete",
            "forget_job",
            "Forget a finished job. Running SDK operations cannot be undone.",
        ),
    ] {
        let mut op = operation(id, desc, None);
        op["parameters"] =
            json!([{"name":"id","in":"path","required":true,"schema":{"type":"string"}}]);
        paths["/v1/jobs/{id}"][method] = op;
    }
    if agent.permits(&Call::Status {}) {
        paths["/v1/status"]["get"] = operation("get_status", "Inspect the current engine.", None);
        paths["/v1/events"]["get"] = json!({"operationId":"events","description":"Stream lifecycle and permitted network snapshots.","responses":{"200":{"description":"Live events","content":{"text/event-stream":{"schema":{"type":"string"}}}}}});
    }
    if agent.permits(&Call::Timeline {}) {
        paths["/v1/room/events"]["get"] = json!({"operationId":"matrixRoomEvents",
            "description":"Receive newly decrypted messages from the selected authorized Matrix room. Reconnect after resync and fetch a timeline snapshot.",
            "responses":{"200":{"description":"Matrix message event stream","content":{"text/event-stream":{"schema":{"type":"string"}}}}}});
    }
    json!({"openapi":"3.1.1","info":{"title":"TheMatrix AI-CORE","version":"1.0.0"},
        "servers":[{"url":"http://127.0.0.1:4001"}],"security":[{"bearerAuth":[]}],
        "components":{"securitySchemes":{"bearerAuth":{"type":"http","scheme":"bearer"}},
        "schemas":{"Error":{"type":"object","required":["code","error"],"properties":{"code":{"type":"string"},"error":{"type":"string"}}}}},
        "paths":paths})
}
