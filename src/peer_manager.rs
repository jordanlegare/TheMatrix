#[cfg(test)]
use std::time::Duration;
use std::{collections::{HashMap,HashSet},path::{Path,PathBuf},time::{SystemTime,UNIX_EPOCH}};
use anyhow::{Context,Result};
use serde::{Deserialize,Serialize};
use tokio::fs;
use tracing::warn;
const VERSION:u8=1;
const MAX_ADDRESSES:usize=16;
const MAX_ADDRESS_LEN:usize=512;
const MAX_BACKOFF:u64=300;
#[derive(Debug,Clone,Copy,Default,PartialEq,Eq,Serialize,Deserialize)]
#[serde(rename_all="snake_case")]
pub enum TrustLevel { #[default] Unknown, RoomTrusted, Trusted, Blocked }
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct PeerRecord {
 pub peer_id:String, #[serde(default)] pub addresses:Vec<String>,
 pub first_seen:u64,pub last_seen:u64,pub expires_at:u64,
 #[serde(default)] pub trust:TrustLevel,#[serde(default)] pub explicit_bootstrap:bool,#[serde(default)] pub last_connected:Option<u64>,
 #[serde(default)] pub last_latency_ms:Option<u64>,#[serde(default)] pub consecutive_failures:u32,
 #[serde(default)] pub retry_after:Option<u64>,
 // This identity is populated only after a signed Matrix announcement is verified.
 #[serde(default)] pub room_id:Option<String>,
 #[serde(default)] pub matrix_user_id:Option<String>,
 #[serde(default)] pub room_issued_at:u64,
 #[serde(default)] pub room_expires_at:u64,
 #[serde(default)] pub capabilities:Vec<String>,
 #[serde(default)] pub signed_announcement:String,
}
impl PeerRecord {
 pub fn is_expired(&self,now:u64)->bool{self.expires_at<=now}
 pub fn retry_ready(&self,now:u64)->bool{self.trust!=TrustLevel::Blocked&&self.retry_after.is_none_or(|t|t<=now)}
 pub fn connection_failed(&mut self,now:u64){self.consecutive_failures=self.consecutive_failures.saturating_add(1);let e=self.consecutive_failures.saturating_sub(1).min(8);let delay=5_u64.saturating_mul(1_u64<<e).min(MAX_BACKOFF);let jitter=u64::from(self.peer_id.bytes().fold(0_u8,|a,b|a.wrapping_add(b)))%5;self.retry_after=Some(now.saturating_add(delay+jitter));}
 pub fn connection_succeeded(&mut self,now:u64,latency:Option<u64>){self.last_connected=Some(now);self.last_seen=now;self.last_latency_ms=latency;self.consecutive_failures=0;self.retry_after=None;}
}
#[derive(Debug,Serialize,Deserialize)]
struct Cache {version:u8,records:Vec<PeerRecord>,#[serde(default)] active_room_id:Option<String>}
#[derive(Debug)]
pub struct PeerDirectory {path:PathBuf,records:HashMap<String,PeerRecord>,active_room_id:Option<String>}
impl PeerDirectory {
 pub async fn load(dir:&Path)->Result<Self>{
  let path=dir.join("peer-directory.json");let mut out=Self{path,records:HashMap::new(),active_room_id:None};
  match fs::read(&out.path).await {
   Ok(bytes)=>{let cache:Cache=match serde_json::from_slice(&bytes) {
     Ok(cache)=>cache,
     Err(error)=>{warn!(%error,"ignoring corrupt peer directory cache");return Ok(out);}
    };
    if cache.version!=VERSION{warn!(version=cache.version,"unsupported peer cache version");return Ok(out);}
    let now=unix_time();
    out.active_room_id=cache.active_room_id.filter(|room|!room.trim().is_empty()&&room.len()<=255);
    for mut r in cache.records.into_iter(){
     // Older caches used Trusted for operator-added bootstrap routes
     // before the explicit_bootstrap field existed. Preserve that durable
     // operator decision when migrating the record to the new schema.
     if r.trust==TrustLevel::Trusted&&!r.explicit_bootstrap{
      r.explicit_bootstrap=true;
     }
     let valid_cached_room = r.room_id.as_ref().is_some_and(|room|!room.trim().is_empty())
      && r.matrix_user_id.as_ref().is_some_and(|user|!user.trim().is_empty())
      && r.room_issued_at>0 && r.room_expires_at>r.room_issued_at
      && r.room_expires_at.saturating_sub(r.room_issued_at)<=900;
     if (r.is_expired(now)&&!matches!(r.trust,TrustLevel::Blocked|TrustLevel::Trusted)&&!valid_cached_room)
      ||r.peer_id.parse::<libp2p::PeerId>().is_err(){continue;}
     r.addresses.retain(|a|valid_peer_address(a,&r.peer_id));r.addresses.truncate(MAX_ADDRESSES);
     // Keep blocked records even without addresses: the block is a durable local policy.
     out.records.insert(r.peer_id.clone(),r);
    }
   },
   Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{},
   Err(e)=>return Err(e).context("could not read peer directory"),
  } Ok(out)
 }
 pub fn records(&self)->impl Iterator<Item=&PeerRecord>{self.records.values()}
 pub fn active_room_id(&self)->Option<&str>{self.active_room_id.as_deref()}
 pub fn set_active_room_id(&mut self,room_id:Option<&str>)->bool{
  let next=room_id.map(str::trim);
  if next.is_some_and(|room|room.is_empty()||room.len()>255){return false;}
  self.active_room_id=next.map(str::to_owned);true
 }
 /// Persist the selected room scope independently from the peer's lease.
 /// Only room announcements verified against Matrix are bound to this scope.
 #[cfg(test)]
 pub fn set_room_authorization(
  &mut self,id:&str,room_id:&str,matrix_user_id:&str,issued_at:u64,expires_at:u64,capabilities:&[String],
 )->bool{
  self.set_room_authorization_with_signed_announcement(
   id,room_id,matrix_user_id,issued_at,expires_at,capabilities,"",
  )
 }
 /// Store the exact signed Matrix discovery event after its sender binding and
 /// signature have been verified. Keeping the origin envelope allows offline
 /// directory snapshots to forward the same authenticated record verbatim.
 // This mirrors the verified announcement fields stored as one atomic authorization update.
 #[allow(clippy::too_many_arguments)]
 pub fn set_room_authorization_with_signed_announcement(
  &mut self,id:&str,room_id:&str,matrix_user_id:&str,issued_at:u64,expires_at:u64,
  capabilities:&[String],signed_announcement:&str,
 )->bool{
  if room_id.trim().is_empty()||room_id.len()>255||matrix_user_id.trim().is_empty()
   ||matrix_user_id.len()>255||capabilities.len()>16||expires_at<=issued_at
   ||expires_at.saturating_sub(issued_at)>900
   ||signed_announcement.len()>16*1024
   ||(!signed_announcement.is_empty()&&!signed_announcement.starts_with("THEMATRIX_DISCOVERY/1 ")){return false;}
  let Some(record)=self.records.get_mut(id) else{return false;};
  if record.trust==TrustLevel::Blocked{return false;}
  record.room_id=Some(room_id.to_owned());
  record.matrix_user_id=Some(matrix_user_id.to_owned());
  record.room_issued_at=issued_at;
  record.room_expires_at=expires_at;
  record.capabilities=capabilities.iter().take(16).cloned().collect();
  record.signed_announcement=signed_announcement.to_owned();
  true
 }
 /// Whether the last Matrix-verified room announcement advertised a capability.
 /// The value is historical while offline; live protocol support is still checked
 /// through Identify before a cached peer is used as an upstream relay.
 pub fn supports_capability(&self,id:&str,capability:&str)->bool{
  self.records.get(id).is_some_and(|record|{
   record.trust!=TrustLevel::Blocked
    && record.capabilities.iter().any(|known|known==capability)
  })
 }
 pub fn is_room_authorized(&self,id:&str,room_id:&str,now:u64)->bool{
  if self.active_room_id.as_deref()!=Some(room_id){return false;}
  self.is_cached_room_member(id,room_id)
   && self.records.get(id).is_some_and(|record|record.room_expires_at>now)
 }
 /// Membership proven by a previously verified signed Matrix announcement.
 /// This deliberately ignores its lease so offline mode can continue using
 /// the last selected room until Matrix can reconcile membership again.
 pub fn is_cached_room_member(&self,id:&str,room_id:&str)->bool{
  if self.active_room_id.as_deref()!=Some(room_id){return false;}
  self.records.get(id).is_some_and(|record|{
   record.trust!=TrustLevel::Blocked
    && (record.trust==TrustLevel::RoomTrusted||record.explicit_bootstrap)
    && record.room_id.as_deref()==Some(room_id)
    && record.room_issued_at>0
    && record.room_expires_at>record.room_issued_at
    && record.room_expires_at.saturating_sub(record.room_issued_at)<=900
    && record.matrix_user_id.as_ref().is_some_and(|user|!user.trim().is_empty())
  })
 }
 #[cfg(test)]
 pub fn room_authorized_peer_ids(&self,room_id:Option<&str>,now:u64)->HashSet<String>{
  let Some(room_id)=room_id else{return HashSet::new();};
  self.records.values().filter(|record|self.is_room_authorized(&record.peer_id,room_id,now))
   .map(|record|record.peer_id.clone()).collect()
 }
 pub fn room_records(&self,room_id:Option<&str>,now:u64)->Vec<PeerRecord>{
  let Some(room_id)=room_id else{return Vec::new();};
  let _=now;
  self.records.values().filter(|record|self.is_cached_room_member(&record.peer_id,room_id))
   .cloned().collect()
 }
 pub fn blocked_peer_ids(&self)->HashSet<String>{
  self.records.values().filter(|r|r.trust==TrustLevel::Blocked).map(|r|r.peer_id.clone()).collect()
 }
 pub fn remember(&mut self,address:&str,ttl:u64)->bool{
  if address.len()>MAX_ADDRESS_LEN{return false;}
  let Some(id)=peer_id_from_address(address) else{return false;};
  if self.is_blocked(&id){return false;}
  let now=unix_time();
  let r=self.records.entry(id.clone()).or_insert_with(||PeerRecord{peer_id:id,addresses:vec![],first_seen:now,last_seen:now,expires_at:now.saturating_add(ttl),trust:TrustLevel::Unknown,explicit_bootstrap:false,last_connected:None,last_latency_ms:None,consecutive_failures:0,retry_after:None,room_id:None,matrix_user_id:None,room_issued_at:0,room_expires_at:0,capabilities:Vec::new(),signed_announcement:String::new()});
  r.last_seen=now;r.expires_at=now.saturating_add(ttl);if !r.addresses.iter().any(|a|a==address){if r.addresses.len()==MAX_ADDRESSES{r.addresses.remove(0);}r.addresses.push(address.to_owned());}true
 }
 pub fn replace_addresses(&mut self,id:&str,addresses:&[String],ttl:u64)->bool{
  if id.parse::<libp2p::PeerId>().is_err()||addresses.len()>MAX_ADDRESSES
   ||addresses.iter().any(|address|!valid_peer_address(address,id)){return false;}
  if self.is_blocked(id){return false;}
  let now=unix_time();
  let record=self.records.entry(id.to_owned()).or_insert_with(||PeerRecord{
   peer_id:id.to_owned(),addresses:Vec::new(),first_seen:now,last_seen:now,
   expires_at:now.saturating_add(ttl),trust:TrustLevel::Unknown,explicit_bootstrap:false,last_connected:None,
   last_latency_ms:None,consecutive_failures:0,retry_after:None,
   room_id:None,matrix_user_id:None,room_issued_at:0,room_expires_at:0,capabilities:Vec::new(),signed_announcement:String::new()
  });
  let mut unique=Vec::new();
  for address in addresses{
   if !unique.contains(address){unique.push(address.clone());}
  }
  record.addresses=unique;
  record.last_seen=now;
  record.expires_at=now.saturating_add(ttl);
  record.retry_after=None;
  true
 }
 pub fn untrusted_peer_ids(&self)->Vec<String>{
  self.records.values().filter(|record|!matches!(record.trust,TrustLevel::Trusted|TrustLevel::Blocked))
   .map(|record|record.peer_id.clone()).collect()
 }
 pub fn expired_untrusted_peer_ids(&self,now:u64)->Vec<String>{
  self.records.values().filter(|record|!matches!(record.trust,TrustLevel::Trusted|TrustLevel::Blocked)&&record.is_expired(now))
   .map(|record|record.peer_id.clone()).collect()
 }
 pub fn withdraw(&mut self,id:&str)->bool{
  if self.is_blocked(id){return false;}
  self.records.remove(id).is_some()
 }
 pub fn set_trust(&mut self,id:&str,trust:TrustLevel)->bool{
  let Some(r)=self.records.get_mut(id) else{return false;};
  r.trust=trust;
  match trust{
   // A block is durable policy, but it must not extend the signed room lease.
   // Keeping the original expiry lets an unblock restore only still-current
   // room state instead of turning a stale address into fresh offline cache.
   TrustLevel::Blocked=>{r.retry_after=None;}
   TrustLevel::Trusted=>{r.explicit_bootstrap=true;r.expires_at=u64::MAX;r.retry_after=None;}
   TrustLevel::RoomTrusted=>{r.explicit_bootstrap=false;r.retry_after=None;}
   TrustLevel::Unknown=>{r.explicit_bootstrap=false;}
  }
  true
 }
 pub fn remember_block(&mut self,id:&str)->bool{
  if id.parse::<libp2p::PeerId>().is_err(){return false;}
  let now=unix_time();
  let r=self.records.entry(id.to_owned()).or_insert_with(||PeerRecord{peer_id:id.to_owned(),addresses:vec![],first_seen:now,last_seen:now,expires_at:now,trust:TrustLevel::Blocked,explicit_bootstrap:false,last_connected:None,last_latency_ms:None,consecutive_failures:0,retry_after:None,room_id:None,matrix_user_id:None,room_issued_at:0,room_expires_at:0,capabilities:Vec::new(),signed_announcement:String::new()});
  // Preserve an existing room lease (and addresses) while blocked. The block
  // itself is retained independently by TrustLevel::Blocked.
  r.trust=TrustLevel::Blocked;r.retry_after=None;true
 }
 pub fn is_blocked(&self,id:&str)->bool{self.records.get(id).is_some_and(|r|r.trust==TrustLevel::Blocked)}
 pub fn is_trusted(&self,id:&str)->bool{self.records.get(id).is_some_and(|r|r.trust==TrustLevel::Trusted)}
 pub fn is_room_trusted(&self,id:&str)->bool{self.records.get(id).is_some_and(|r|r.trust==TrustLevel::RoomTrusted)}
 pub fn is_explicit_bootstrap(&self,id:&str)->bool{self.records.get(id).is_some_and(|r|r.explicit_bootstrap)}
 /// Trust a peer locally because its signed announcement came from a joined
 /// member of the selected room. Unlike an explicit bootstrap, this trust
 /// remains bounded by the room announcement lease and current membership.
 pub fn mark_room_trusted(&mut self,id:&str)->bool{
  let Some(record)=self.records.get_mut(id) else{return false;};
  if record.trust==TrustLevel::Blocked{return false;}
  if !record.explicit_bootstrap{record.trust=TrustLevel::RoomTrusted;}
  record.retry_after=None;
  true
 }
 pub fn mark_explicit_bootstrap(&mut self,id:&str)->bool{
  let Some(record)=self.records.get_mut(id) else{return false;};
  if record.trust==TrustLevel::Blocked{return false;}
  record.explicit_bootstrap=true;
  record.trust=TrustLevel::Trusted;
  record.expires_at=u64::MAX;
  record.retry_after=None;
  true
 }
 pub fn mark_dialing(&mut self,id:&str,now:u64){if let Some(r)=self.records.get_mut(id){r.retry_after=Some(now.saturating_add(30));}}
 pub fn mark_connected(&mut self,id:&str,latency:Option<u64>){if let Some(r)=self.records.get_mut(id){r.connection_succeeded(unix_time(),latency);}}
 pub fn mark_failed(&mut self,id:&str){if let Some(r)=self.records.get_mut(id){r.connection_failed(unix_time());}}
 /// Return retry addresses for at most `peer_limit` peers so a large room
  /// cannot monopolize the DHT event loop with one unbounded reconnect burst.
  #[cfg(test)]
  pub fn retry_candidates(&self,now:u64,peer_limit:usize)->Vec<String>{
   self.retry_candidates_excluding(now,peer_limit,&HashSet::new())
  }
  /// Select only peers that are not already connected or being dialed. Applying
  /// exclusions before the batch limit prevents connected peers from starving
  /// later entries in a large room directory.
  #[cfg(test)]
  pub fn retry_candidates_excluding(
   &self,now:u64,peer_limit:usize,excluded:&HashSet<String>,
  )->Vec<String>{
   self.retry_candidates_excluding_with_cached_room(now,peer_limit,excluded,false)
  }
  /// Offline mode may reconnect a cached room member after its generic route
  /// TTL expires. This does not grant membership by itself: callers still
  /// re-check the active room binding and local block policy before dialing.
  pub fn retry_candidates_excluding_with_cached_room(
   &self,now:u64,peer_limit:usize,excluded:&HashSet<String>,allow_expired_cached_room:bool,
  )->Vec<String>{
   if peer_limit==0{return Vec::new();}
   let active_room=self.active_room_id.as_deref();
   // Select the least-recently-connected eligible peers first. HashMap iteration
   // order is intentionally not used here: on a large room it could repeatedly
   // fill the bounded working set with the same arbitrary subset and starve the
   // remaining cached peers from inventory refresh and provider discovery.
   let mut eligible=self.records.values().filter(|record|{
    let route_expired=record.is_expired(now);
    let cached_room_route=allow_expired_cached_room
     && active_room.is_some_and(|room|self.is_cached_room_member(&record.peer_id,room));
    !excluded.contains(&record.peer_id)
     && (record.trust==TrustLevel::Trusted||!route_expired||cached_room_route)
     && record.retry_ready(now) && !record.addresses.is_empty()
   }).collect::<Vec<_>>();
   eligible.sort_by_key(|record|{
    (record.last_connected.unwrap_or(0),record.last_seen,record.peer_id.clone())
   });
   eligible.into_iter().take(peer_limit)
    .flat_map(|record|record.addresses.iter().cloned()).collect()
  }
 pub fn expire(&mut self,now:u64,retain_cached_room_members:bool)->usize{
  let n=self.records.len();
  let active_room=self.active_room_id.clone();
  self.records.retain(|id,r|{
   matches!(r.trust,TrustLevel::Blocked|TrustLevel::Trusted)
    || !r.is_expired(now)
    || (retain_cached_room_members&&active_room.as_deref().is_some_and(|room|self_record_is_cached_room_member(id,r,room)))
  });
  n-self.records.len()
 }
 pub async fn save(&self)->Result<()>{
  if let Some(parent)=self.path.parent(){fs::create_dir_all(parent).await.context("create peer cache directory")?;}
  let mut records:Vec<_>=self.records.values().cloned().collect();records.sort_by(|a,b|a.peer_id.cmp(&b.peer_id));
  let bytes=serde_json::to_vec_pretty(&Cache{version:VERSION,records,active_room_id:self.active_room_id.clone()}).context("serialize peer directory")?;
  let tmp=self.path.with_extension(format!("json.{}.tmp",uuid::Uuid::new_v4()));fs::write(&tmp,bytes).await.context("write peer directory")?;
  #[cfg(unix)]{use std::os::unix::fs::PermissionsExt;if let Err(e)=std::fs::set_permissions(&tmp,std::fs::Permissions::from_mode(0o600)){let _=fs::remove_file(&tmp).await;return Err(e).context("restrict peer cache permissions");}}
  fs::rename(&tmp,&self.path).await.context("atomically save peer directory")?;Ok(())
 }
}
fn self_record_is_cached_room_member(id:&str,r:&PeerRecord,room:&str)->bool{
 let _=id;
 r.trust!=TrustLevel::Blocked
  && (r.trust==TrustLevel::RoomTrusted||r.explicit_bootstrap)
  && r.room_id.as_deref()==Some(room)
  && r.room_issued_at>0 && r.room_expires_at>r.room_issued_at
  && r.room_expires_at.saturating_sub(r.room_issued_at)<=900
  && r.matrix_user_id.as_ref().is_some_and(|user|!user.trim().is_empty())
}
fn peer_id_from_address(address:&str)->Option<String>{
 let address=address.parse::<libp2p::Multiaddr>().ok()?;
 match address.iter().last()?{libp2p::multiaddr::Protocol::P2p(id)=>Some(id.to_string()),_=>None}
}
fn valid_peer_address(address:&str,id:&str)->bool{
 address.len()<=MAX_ADDRESS_LEN&&peer_id_from_address(address).as_deref()==Some(id)
}
pub fn unix_time()->u64{SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()}
#[cfg(test)]
pub fn retry_delay(failures:u32)->Duration{let e=failures.saturating_sub(1).min(8);Duration::from_secs(5_u64.saturating_mul(1_u64<<e).min(MAX_BACKOFF))}
#[cfg(test)]mod tests{use super::*;#[test]fn retry_backoff_is_bounded(){assert_eq!(retry_delay(1),Duration::from_secs(5));assert_eq!(retry_delay(2),Duration::from_secs(10));assert_eq!(retry_delay(99),Duration::from_secs(MAX_BACKOFF));}
#[test]fn rejects_malformed_addresses(){let mut d=PeerDirectory{path:PathBuf::from("unused"),records:HashMap::new(),active_room_id:None};assert!(!d.remember("not-an-address",60));assert!(!d.remember("/ip4/127.0.0.1/tcp/4001",60));}
#[test]fn blocked_peers_remain_blocked_and_cannot_be_reintroduced(){
 let mut d=PeerDirectory{path:PathBuf::from("unused"),records:HashMap::new(),active_room_id:None};
 let key=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
 let address=format!("/ip4/127.0.0.1/tcp/4001/p2p/{key}");
 assert!(d.remember(&address,600));assert!(d.set_trust(&key,TrustLevel::Blocked));
 assert!(!d.remember(&address,600));assert!(d.is_blocked(&key));
 assert!(d.retry_candidates(unix_time(),10).is_empty());assert_eq!(d.expire(unix_time(),false),0);
}
#[test]fn three_peer_topology_retains_multiple_bootstrap_candidates(){
 let mut d=PeerDirectory{path:PathBuf::from("unused"),records:HashMap::new(),active_room_id:None};
 let peers=(0..3).map(|_|libp2p::identity::Keypair::generate_ed25519().public().to_peer_id().to_string()).collect::<Vec<_>>();
 for id in &peers {let address=format!("/ip4/127.0.0.1/tcp/4001/p2p/{id}");assert!(d.remember(&address,600));}
 assert_eq!(d.retry_candidates(unix_time(),10).len(),3);
 assert!(d.set_trust(&peers[1],TrustLevel::Blocked));
 assert_eq!(d.retry_candidates(unix_time(),10).len(),2);
}
#[test]fn reconnect_candidates_rotate_by_least_recent_connection_not_hashmap_order(){
 let mut directory=PeerDirectory{path:PathBuf::from("unused"),records:HashMap::new(),active_room_id:None};
 let peers=(0..3).map(|_|libp2p::identity::Keypair::generate_ed25519().public().to_peer_id().to_string()).collect::<Vec<_>>();
 let mut addresses=HashMap::new();
 for (index,peer) in peers.iter().enumerate(){
  let address=format!("/ip4/203.0.113.{}/tcp/4001/p2p/{peer}",20+index);
  assert!(directory.remember(&address,600));
  addresses.insert(peer.clone(),address);
 }
 directory.records.get_mut(&peers[0]).unwrap().last_connected=Some(300);
 directory.records.get_mut(&peers[1]).unwrap().last_connected=Some(100);
 directory.records.get_mut(&peers[2]).unwrap().last_connected=None;
 let selected=directory.retry_candidates_excluding(unix_time(),2,&HashSet::new());
 assert_eq!(selected,vec![addresses[&peers[2]].clone(),addresses[&peers[1]].clone()]);
}

#[test]fn reconnect_batch_excludes_connected_peers_before_applying_limit(){
  let mut directory=PeerDirectory{path:PathBuf::from("unused"),records:HashMap::new(),active_room_id:None};
  let peers=(0..3).map(|_|libp2p::identity::Keypair::generate_ed25519().public().to_peer_id().to_string()).collect::<Vec<_>>();
  for peer in &peers {
   let address=format!("/ip4/127.0.0.1/tcp/4001/p2p/{peer}");
   assert!(directory.remember(&address,600));
  }
  let excluded=HashSet::from([peers[0].clone(),peers[1].clone()]);
  let expected=format!("/ip4/127.0.0.1/tcp/4001/p2p/{}",peers[2]);
  assert_eq!(directory.retry_candidates_excluding(unix_time(),1,&excluded),vec![expected]);
}

#[tokio::test]async fn peer_cache_persists_records_and_block_decisions(){
 let dir=std::env::temp_dir().join(format!("thematrix-peer-cache-{}",uuid::Uuid::new_v4()));
 let id=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
 let address=format!("/ip4/127.0.0.1/tcp/4001/p2p/{id}");
 let mut directory=PeerDirectory::load(&dir).await.expect("load cache");
 assert!(directory.remember(&address,600));assert!(directory.remember_block(&id));
 directory.save().await.expect("save cache");drop(directory);
 let loaded=PeerDirectory::load(&dir).await.expect("reload cache");
 assert!(loaded.is_blocked(&id));assert_eq!(loaded.records().count(),1);
 let _=fs::remove_dir_all(dir).await;
}
#[test]fn peer_directory_accepts_more_than_two_thousand_room_peers(){
  let mut directory=PeerDirectory{path:PathBuf::from("unused"),records:HashMap::new(),active_room_id:None};
  for _ in 0..2_500 {
   let id=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
   let address=format!("/ip4/203.0.113.1/tcp/4001/p2p/{id}");
   assert!(directory.remember(&address,600));
  }
  assert_eq!(directory.records().count(),2_500);
  assert_eq!(directory.retry_candidates(unix_time(),32).len(),32);
 }

#[test]fn trusted_peer_remains_a_retry_candidate_after_connection_failure(){
 let mut d=PeerDirectory{path:PathBuf::from("unused"),records:HashMap::new(),active_room_id:None};
 let key=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
 let address=format!("/ip4/203.0.113.9/tcp/4001/p2p/{key}");
 assert!(d.remember(&address,600));
 assert!(d.set_trust(&key,TrustLevel::Trusted));
 d.mark_failed(&key);
 let retry_at=d.records().find(|record|record.peer_id==key).unwrap().retry_after.unwrap();
 assert!(d.retry_candidates(retry_at.saturating_sub(1),10).is_empty());
 assert_eq!(d.retry_candidates(retry_at+1,10),vec![address]);
}

#[test]fn remembers_valid_peer_multiaddresses(){
 let mut d=PeerDirectory{path:PathBuf::from("unused"),records:HashMap::new(),active_room_id:None};
 let key=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
 let address=format!("/ip4/127.0.0.1/tcp/4001/p2p/{key}");
 assert!(d.remember(&address,600));assert_eq!(d.records().count(),1);
}
#[test]fn room_peer_snapshot_replaces_old_addresses_instead_of_accumulating_them(){
 let mut d=PeerDirectory{path:PathBuf::from("unused"),records:HashMap::new(),active_room_id:None};
 let key=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
 let old=format!("/ip4/203.0.113.1/tcp/4001/p2p/{key}");
 let direct=format!("/ip4/203.0.113.2/tcp/4001/p2p/{key}");
 let quic=format!("/ip6/2001:db8::2/udp/4001/quic-v1/p2p/{key}");
 assert!(d.remember(&old,600));
 assert!(d.replace_addresses(&key,&[direct.clone(),quic.clone()],900));
 let record=d.records().find(|record|record.peer_id==key).expect("room peer record");
 assert_eq!(record.addresses,vec![direct,quic]);
 assert!(!record.addresses.contains(&old));
}
#[test]fn unknown_room_peer_leases_expire_but_explicit_trust_survives(){
 let mut d=PeerDirectory{path:PathBuf::from("unused"),records:HashMap::new(),active_room_id:None};
 let key=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
 let address=format!("/ip4/203.0.113.3/tcp/4001/p2p/{key}");
 let now=unix_time();
 assert!(d.replace_addresses(&key,std::slice::from_ref(&address),10));
 assert_eq!(d.expired_untrusted_peer_ids(now+11),vec![key.clone()]);
 assert_eq!(d.expire(now+11,false),1);
 assert_eq!(d.records().count(),0);

 assert!(d.remember(&address,10));
 assert!(d.set_trust(&key,TrustLevel::Trusted));
 assert_eq!(d.expire(now+100,false),0);
 assert!(d.is_trusted(&key));
}
#[test]fn blocked_room_peer_cannot_be_reintroduced_by_a_new_snapshot(){
 let mut d=PeerDirectory{path:PathBuf::from("unused"),records:HashMap::new(),active_room_id:None};
 let key=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
 let address=format!("/ip4/203.0.113.4/tcp/4001/p2p/{key}");
 assert!(d.remember(&address,600));
 assert!(d.remember_block(&key));
 assert!(!d.replace_addresses(&key,&[address],900));
 assert!(d.is_blocked(&key));
}
#[tokio::test]async fn legacy_trusted_cache_record_preserves_operator_bootstrap_trust(){
 let dir=std::env::temp_dir().join(format!("thematrix-legacy-peer-cache-{}",uuid::Uuid::new_v4()));
 let key=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
 let address=format!("/ip4/203.0.113.6/tcp/4001/p2p/{key}");
 let mut directory=PeerDirectory{path:dir.join("peer-directory.json"),records:HashMap::new(),active_room_id:None};
 let now=unix_time();
 directory.records.insert(key.clone(),PeerRecord{
  peer_id:key.clone(),addresses:vec![address.clone()],first_seen:now,last_seen:now,
  expires_at:u64::MAX,trust:TrustLevel::Trusted,explicit_bootstrap:false,
  last_connected:None,last_latency_ms:None,consecutive_failures:0,retry_after:None,
  room_id:None,matrix_user_id:None,room_issued_at:0,room_expires_at:0,capabilities:Vec::new(),signed_announcement:String::new(),
 });
 directory.save().await.expect("write legacy-style peer cache");
 let loaded=PeerDirectory::load(&dir).await.expect("load migrated peer cache");
 let record=loaded.records().find(|record|record.peer_id==key).expect("migrated record");
 assert_eq!(record.trust,TrustLevel::Trusted);
 assert!(record.explicit_bootstrap);
 assert_eq!(loaded.retry_candidates(unix_time(),10),vec![address]);
 let _=fs::remove_dir_all(dir).await;
}

#[test]fn unblocking_an_expired_room_peer_does_not_refresh_its_lease(){
 let mut d=PeerDirectory{path:PathBuf::from("unused"),records:HashMap::new(),active_room_id:None};
 let key=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
 let address=format!("/ip4/203.0.113.7/tcp/4001/p2p/{key}");
 assert!(d.remember(&address,10));
 let record_expiry=d.records().find(|record|record.peer_id==key).unwrap().expires_at;
 assert!(d.remember_block(&key));
 assert_eq!(d.records().find(|record|record.peer_id==key).unwrap().expires_at,record_expiry);
 assert!(d.set_trust(&key,TrustLevel::Unknown));
 assert_eq!(d.records().find(|record|record.peer_id==key).unwrap().expires_at,record_expiry);
 assert!(!d.retry_candidates(record_expiry+1,10).contains(&address));
 assert_eq!(d.expire(record_expiry+1,false),1);
}

#[test]fn room_trust_is_local_but_scoped_to_the_signed_lease(){
 let mut d=PeerDirectory{path:PathBuf::from("unused"),records:HashMap::new(),active_room_id:None};
 let key=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
 let address=format!("/ip4/203.0.113.8/tcp/4001/p2p/{key}");
 let now=unix_time();
 assert!(d.replace_addresses(&key,std::slice::from_ref(&address),600));
 assert!(d.mark_room_trusted(&key));
 assert!(d.is_room_trusted(&key));
 assert!(!d.is_trusted(&key));
 assert!(!d.is_explicit_bootstrap(&key));
 assert!(d.untrusted_peer_ids().contains(&key));
 assert_eq!(d.expired_untrusted_peer_ids(now+601),vec![key.clone()]);
 assert!(!d.retry_candidates(now+601,10).contains(&address));
 assert_eq!(d.expire(now+601,false),1);
}

#[test]fn room_trusted_peer_can_remain_admitted_without_a_dial_address(){
 let mut d=PeerDirectory{path:PathBuf::from("unused"),records:HashMap::new(),active_room_id:None};
 let key=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
 let address=format!("/ip4/203.0.113.10/tcp/4001/p2p/{key}");
 assert!(d.replace_addresses(&key,std::slice::from_ref(&address),600));
 assert!(d.mark_room_trusted(&key));
 assert!(d.replace_addresses(&key,&[],600));
 let record=d.records().find(|record|record.peer_id==key).expect("room peer record remains");
 assert!(record.addresses.is_empty());
 assert_eq!(record.trust,TrustLevel::RoomTrusted);
 assert!(!d.retry_candidates(unix_time(),10).contains(&address));
 assert!(d.untrusted_peer_ids().contains(&key));
}

#[tokio::test]async fn room_trust_survives_restart_without_becoming_a_bootstrap_override(){
 let dir=std::env::temp_dir().join(format!("thematrix-room-trust-{}",uuid::Uuid::new_v4()));
 let key=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
 let address=format!("/ip4/203.0.113.9/tcp/4001/p2p/{key}");
 let mut directory=PeerDirectory::load(&dir).await.expect("load cache");
 assert!(directory.replace_addresses(&key,std::slice::from_ref(&address),600));
 assert!(directory.mark_room_trusted(&key));
 directory.save().await.expect("save room trust");
 drop(directory);
 let loaded=PeerDirectory::load(&dir).await.expect("reload room trust");
 assert!(loaded.is_room_trusted(&key));
 assert!(!loaded.is_trusted(&key));
 assert!(!loaded.is_explicit_bootstrap(&key));
 let _=fs::remove_dir_all(dir).await;
}

#[test]fn explicit_bootstrap_survives_block_and_unblock_without_losing_its_route(){
 let mut d=PeerDirectory{path:PathBuf::from("unused"),records:HashMap::new(),active_room_id:None};
 let key=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
 let address=format!("/ip4/203.0.113.5/tcp/4001/p2p/{key}");
 assert!(d.remember(&address,600));
 assert!(d.mark_explicit_bootstrap(&key));
 assert!(d.is_trusted(&key));
 assert!(d.is_explicit_bootstrap(&key));
 assert!(d.remember_block(&key));
 assert!(d.is_blocked(&key));
 assert_eq!(d.retry_candidates(unix_time(),10).len(),0);
 assert!(d.records().find(|record|record.peer_id==key).unwrap().addresses.contains(&address));
 assert!(d.set_trust(&key,TrustLevel::Trusted));
 assert!(d.is_explicit_bootstrap(&key));
 assert_eq!(d.retry_candidates(unix_time(),10),vec![address]);
}
}
#[test]fn cached_relay_capability_is_taken_from_the_signed_room_record_and_blocks_win(){
 let mut directory=PeerDirectory{path:PathBuf::from("unused"),records:HashMap::new(),active_room_id:None};
 let key=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
 let address=format!("/ip4/203.0.113.11/tcp/4001/p2p/{key}");
 let room="!relay-capability:example.org";
 let now=unix_time();
 assert!(directory.remember(&address,600));
 assert!(directory.mark_room_trusted(&key));
 assert!(directory.set_room_authorization(
  &key,room,"@relay:example.org",now,now.saturating_add(600),&["kad".into(),"relay".into()],
 ));
 assert!(directory.supports_capability(&key,"relay"));
 assert!(!directory.supports_capability(&key,"file-transfer"));
 assert!(directory.remember_block(&key));
 assert!(!directory.supports_capability(&key,"relay"));
}

#[test]fn cached_room_authorization_is_room_scoped_and_expires_at_the_signed_lease(){
 let mut directory=PeerDirectory{path:PathBuf::from("unused"),records:HashMap::new(),active_room_id:None};
 let key=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
 let address=format!("/ip4/203.0.113.8/tcp/4001/p2p/{key}");
 let room="!selected:example.org";
 let now=unix_time();
 assert!(directory.remember(&address,120));
 assert!(directory.mark_room_trusted(&key));
 assert!(directory.set_room_authorization(&key,room,"@peer:example.org",now,now.saturating_add(600),&["kad".into(),"file-transfer".into()]));
 assert!(directory.set_active_room_id(Some(room)));
 assert!(directory.is_room_authorized(&key,room,now));
 assert!(!directory.is_room_authorized(&key,"!other:example.org",now));
 assert!(directory.room_authorized_peer_ids(Some(room),now).contains(&key));
 assert!(!directory.is_room_authorized(&key,room,now+600));
 assert!(!directory.is_room_authorized(&key,room,now+601));
 assert!(directory.remember_block(&key));
 assert!(!directory.is_room_authorized(&key,room,now));
}

#[tokio::test]async fn selected_room_scope_and_cached_signed_peer_identity_survive_restart(){
 let dir=std::env::temp_dir().join(format!("thematrix-room-scope-{}",uuid::Uuid::new_v4()));
 let key=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
 let address=format!("/ip4/203.0.113.10/tcp/4001/p2p/{key}");
 let room="!cached:example.org";
 let mut directory=PeerDirectory::load(&dir).await.expect("new peer cache");
 let now=unix_time();
 assert!(directory.remember(&address,600));
 assert!(directory.mark_room_trusted(&key));
 assert!(directory.set_room_authorization(&key,room,"@cached:example.org",now,now.saturating_add(600),&["kad".into(),"relay".into()]));
 assert!(directory.set_active_room_id(Some(room)));
 directory.save().await.expect("persist room authorization");
 drop(directory);
 let loaded=PeerDirectory::load(&dir).await.expect("reload peer cache");
 assert_eq!(loaded.active_room_id(),Some(room));
 assert!(loaded.is_room_authorized(&key,room,now));
 assert!(loaded.is_cached_room_member(&key,room));
 let record=loaded.room_records(Some(room),unix_time()).pop().expect("cached room peer");
 assert_eq!(record.matrix_user_id.as_deref(),Some("@cached:example.org"));
 assert_eq!(record.capabilities,vec!["kad","relay"]);
 assert_eq!(record.room_expires_at,now.saturating_add(600));
 assert!(!loaded.is_room_authorized(&key,room,now.saturating_add(601)));
 assert!(loaded.is_cached_room_member(&key,room));
 let _=fs::remove_dir_all(dir).await;
}

#[test]fn cached_room_membership_can_survive_lease_expiry_only_when_offline_policy_is_selected(){
 let mut d=PeerDirectory{path:PathBuf::from("unused"),records:HashMap::new(),active_room_id:Some("!offline:example.org".into())};
 let key=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
 let address=format!("/ip4/203.0.113.22/tcp/4001/p2p/{key}");
 let now=unix_time();
 assert!(d.remember(&address,60));
 assert!(d.mark_room_trusted(&key));
 assert!(d.set_room_authorization(&key,"!offline:example.org","@peer:example.org",now,now+900,&["kad".into()]));
 assert!(d.is_room_authorized(&key,"!offline:example.org",now+899));
 assert!(!d.is_room_authorized(&key,"!offline:example.org",now+900));
 assert!(d.is_cached_room_member(&key,"!offline:example.org"));
 assert!(!d.is_cached_room_member(&key,"!different:example.org"));
 assert!(d.remember_block(&key));
 assert!(!d.is_cached_room_member(&key,"!offline:example.org"));
}

#[test]fn offline_cached_room_members_remain_retry_candidates_after_route_ttl(){
 let mut d=PeerDirectory{path:PathBuf::from("unused"),records:HashMap::new(),active_room_id:Some("!offline-retry:example.org".into())};
 let key=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
 let address=format!("/ip4/203.0.113.23/tcp/4001/p2p/{key}");
 let now=unix_time();
 assert!(d.remember(&address,10));
 assert!(d.mark_room_trusted(&key));
 assert!(d.set_room_authorization(
  &key,"!offline-retry:example.org","@peer:example.org",now,now+900,&["kad".into()]
 ));
 assert!(d.retry_candidates_excluding_with_cached_room(now+11,10,&HashSet::new(),false).is_empty());
 assert_eq!(d.retry_candidates_excluding_with_cached_room(now+11,10,&HashSet::new(),true),vec![address.clone()]);
 assert!(d.remember_block(&key));
 assert!(d.retry_candidates_excluding_with_cached_room(now+11,10,&HashSet::new(),true).is_empty());
}
