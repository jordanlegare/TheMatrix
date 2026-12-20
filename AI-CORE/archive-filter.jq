def wanted($roles):
  .type == "matrix_message"
  and ((.file // false) == false)
  and ((.sender // "") as $sender | ($roles | has($sender)))
  and ((.event_id // "") | type == "string" and length > 0)
  and ((.body // "") | type == "string")
  and ((.body // "") | startswith("THEMATRIX_DISCOVERY/1 ") | not);

def room_messages:
  if .type == "matrix_message" then .
  elif ((.type == "timeline_resync" or .type == "stream_reconnecting")
        and (.snapshot.timeline | type == "array")) then
    .snapshot.timeline[] | {type:"matrix_message", event_id, sender, body, file}
  else empty
  end;

def feed:
  if $ARGS.named.guided == true and .type != "matrix_message"
  then ({status: .type}, room_messages)
  else room_messages
  end;

foreach (inputs | feed) as $event
  ({seen: ($baseline[-256:] // []), row: null};
   if $event.status then .row = {type: $event.status}
   elif ($event | wanted($roles)) and (.seen | index($event.event_id)) == null
   then {seen: ((.seen + [$event.event_id])[-256:]),
         row: {role: $roles[$event.sender], event_id: $event.event_id, body: $event.body}}
   else {seen: .seen, row: null}
   end;
   .row // empty)
