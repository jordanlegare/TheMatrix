use std::{collections::{HashMap,HashSet},path::{Path,PathBuf},time::{Duration,SystemTime,UNIX_EPOCH}};
use anyhow::{Context,Result};
use serde::{Deserialize,Serialize};
use tokio::fs;
use tracing::warn;
const VERSION:u8=1;
const MAX_PEERS:usize=2000;
const MAX_ADDRESSES:usize=16;
const MAX_ADDRESS_LEN:usize=512;
const MAX_BACKOFF:u64=300;
#[derive(Debug,Clone,Copy,Default,PartialEq,Eq,Serialize,Deserialize)]
#[serde(rename_all="snake_case")]
pub enum TrustLevel { #[default] Unknown, Trusted, Blocked }
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct PeerRecord {
 pub peer_id:String, #[serde(default)] pub addresses:Vec<String>,
 pub first_seen:u64,pub last_seen:u64,pub expires_at:u64,
 #[serde(default)] pub trust:TrustLevel,#[serde(default)] pub last_connected:Option<u64>,
 #[serde(default)] pub last_latency_ms:Option<u64>,#[serde(default)] pub consecutive_failures:u32,
 #[serde(default)] pub retry_after:Option<u64>,
}
impl PeerRecord {
 pub fn is_expired(&self,now:u64)->bool{self.expires_at<=now}
 pub fn retry_ready(&self,now:u64)->bool{self.trust!=TrustLevel::Blocked&&self.retry_after.is_none_or(|t|t<=now)}
 pub fn connection_failed(&mut self,now:u64){self.consecutive_failures=self.consecutive_failures.saturating_add(1);let e=self.consecutive_failures.saturating_sub(1).min(8);let delay=5_u64.saturating_mul(1_u64<<e).min(MAX_BACKOFF);let jitter=u64::from(self.peer_id.bytes().fold(0_u8,|a,b|a.wrapping_add(b)))%5;self.retry_after=Some(now.saturating_add(delay+jitter));}
 pub fn connection_succeeded(&mut self,now:u64,latency:Option<u64>){self.last_connected=Some(now);self.last_seen=now;self.last_latency_ms=latency;self.consecutive_failures=0;self.retry_after=None;}
}
#[derive(Debug,Serialize,Deserialize)]
struct Cache {version:u8,records:Vec<PeerRecord>}
#[derive(Debug)]
pub struct PeerDirectory {path:PathBuf,records:HashMap<String,PeerRecord>}
impl PeerDirectory {
 pub async fn load(dir:&Path)->Result<Self>{
  let path=dir.join("peer-directory.json");let mut out=Self{path,records:HashMap::new()};
  match fs::read(&out.path).await {
   Ok(bytes)=>{let cache:Cache=serde_json::from_slice(&bytes).context("invalid peer directory cache")?;
    if cache.version!=VERSION{warn!(version=cache.version,"unsupported peer cache version");return Ok(out);}
    let now=unix_time();for mut r in cache.records.into_iter().take(MAX_PEERS){if r.is_expired(now)||r.peer_id.is_empty(){continue;}
     r.addresses.retain(|a|a.len()<=MAX_ADDRESS_LEN&&a.ends_with(&format!("/p2p/{}",r.peer_id)));r.addresses.truncate(MAX_ADDRESSES);
     if !r.addresses.is_empty()&&r.trust!=TrustLevel::Blocked{out.records.insert(r.peer_id.clone(),r);}
    }
   },
   Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{},
   Err(e)=>return Err(e).context("could not read peer directory"),
  } Ok(out)
 }
 pub fn records(&self)->impl Iterator<Item=&PeerRecord>{self.records.values()}
 pub fn blocked_peer_ids(&self)->HashSet<String>{self.records.values().filter(|r|r.trust==TrustLevel::Blocked).map(|r|r.peer_id.clone()).collect()}
 pub fn remember(&mut self,address:&str,ttl:u64)->bool{
  if address.len()>MAX_ADDRESS_LEN{return false;}let Some((_,id))=address.rsplit_once("/p2p/") else{return false;};
  if id.is_empty()||id.contains('/') {return false;}let now=unix_time();
  let r=self.records.entry(id.to_owned()).or_insert_with(||PeerRecord{peer_id:id.to_owned(),addresses:vec![],first_seen:now,last_seen:now,expires_at:now+ttl,trust:TrustLevel::Unknown,last_connected:None,last_latency_ms:None,consecutive_failures:0,retry_after:None});
  r.last_seen=now;r.expires_at=now.saturating_add(ttl);if !r.addresses.iter().any(|a|a==address){if r.addresses.len()==MAX_ADDRESSES{r.addresses.remove(0);}r.addresses.push(address.to_owned());}true
 }
 pub fn withdraw(&mut self,id:&str)->bool{self.records.remove(id).is_some()}
 pub fn set_trust(&mut self,id:&str,trust:TrustLevel)->bool{let Some(r)=self.records.get_mut(id) else{return false;};r.trust=trust;if trust==TrustLevel::Blocked{r.addresses.clear();}true}
 pub fn mark_connected(&mut self,id:&str,latency:Option<u64>){if let Some(r)=self.records.get_mut(id){r.connection_succeeded(unix_time(),latency);}}
 pub fn mark_failed(&mut self,id:&str){if let Some(r)=self.records.get_mut(id){r.connection_failed(unix_time());}}
 pub fn retry_candidates(&self,now:u64)->Vec<String>{self.records.values().filter(|r|!r.is_expired(now)&&r.retry_ready(now)).flat_map(|r|r.addresses.iter().cloned()).collect()}
 pub fn expire(&mut self,now:u64)->usize{let n=self.records.len();self.records.retain(|_,r|!r.is_expired(now)&&r.trust!=TrustLevel::Blocked);n-self.records.len()}
 pub async fn save(&self)->Result<()>{
  if let Some(parent)=self.path.parent(){fs::create_dir_all(parent).await.context("create peer cache directory")?;}
  let mut records:Vec<_>=self.records.values().cloned().collect();records.sort_by(|a,b|a.peer_id.cmp(&b.peer_id));
  let bytes=serde_json::to_vec_pretty(&Cache{version:VERSION,records}).context("serialize peer directory")?;
  let tmp=self.path.with_extension(format!("json.{}.tmp",uuid::Uuid::new_v4()));fs::write(&tmp,bytes).await.context("write peer directory")?;
  #[cfg(unix)]{use std::os::unix::fs::PermissionsExt;if let Err(e)=std::fs::set_permissions(&tmp,std::fs::Permissions::from_mode(0o600)){let _=fs::remove_file(&tmp).await;return Err(e).context("restrict peer cache permissions");}}
  fs::rename(&tmp,&self.path).await.context("atomically save peer directory")?;Ok(())
 }
}
pub fn unix_time()->u64{SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()}
pub fn retry_delay(failures:u32)->Duration{let e=failures.saturating_sub(1).min(8);Duration::from_secs(5_u64.saturating_mul(1_u64<<e).min(MAX_BACKOFF))}
#[cfg(test)]mod tests{use super::*;#[test]fn retry_backoff_is_bounded(){assert_eq!(retry_delay(1),Duration::from_secs(5));assert_eq!(retry_delay(2),Duration::from_secs(10));assert_eq!(retry_delay(99),Duration::from_secs(MAX_BACKOFF));}
#[test]fn rejects_malformed_addresses(){let mut d=PeerDirectory{path:PathBuf::from("unused"),records:HashMap::new()};assert!(!d.remember("not-an-address",60));assert!(!d.remember("/ip4/127.0.0.1/tcp/4001",60));}
#[test]fn trust_blocks_retry_candidates(){let mut d=PeerDirectory{path:PathBuf::from("unused"),records:HashMap::new()};let id="12D3KooWQwFakePeerId";let a=format!("/ip4/127.0.0.1/tcp/4001/p2p/{id}");assert!(d.remember(&a,600));assert!(d.set_trust(id,TrustLevel::Blocked));assert_eq!(d.expire(unix_time()),1);assert_eq!(d.records().count(),0);}
}