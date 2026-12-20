use super::*;

#[test]
fn saved_roster_classifies_peers_and_retains_idle_roles() -> Result<()> {
    let roster = Roster::parse(DEFAULT_ROSTER.as_bytes())?;
    assert_eq!(roster.roster_id, "admin-led-research");
    assert_eq!(roster.peer_batches.len(), 3);
    let roles = roster.expand(16)?;
    assert_eq!(roles.len(), 16);
    assert_eq!(
        roles
            .iter()
            .filter(|role| role.class == Class::Peer)
            .count(),
        14
    );
    assert_eq!(roles.iter().filter(|role| !role.assigned).count(), 4);
    assert!(
        roles
            .iter()
            .filter(|role| role.class == Class::Peer)
            .all(|role| role.batch.is_some() && role.axis.is_some())
    );
    assert!(
        roles
            .iter()
            .any(|role| role.batch.as_deref() == Some("verification")
                && role.axis.as_deref() == Some("Methods and uncertainty"))
    );
    Ok(())
}

#[test]
fn malformed_roster_cannot_turn_a_peer_into_a_coordinator() -> Result<()> {
    let mut raw: serde_json::Value = serde_json::from_str(DEFAULT_ROSTER)?;
    raw["peer_batches"][0]["roles"][0]["role_class"] = "coordinator".into();
    assert!(Roster::parse(&serde_json::to_vec(&raw)?).is_err());
    let mut duplicate: serde_json::Value = serde_json::from_str(DEFAULT_ROSTER)?;
    duplicate["peer_batches"][1]["roles"][0]["id"] =
        duplicate["peer_batches"][0]["roles"][0]["id"].clone();
    assert!(Roster::parse(&serde_json::to_vec(&duplicate)?).is_err());
    Ok(())
}

#[test]
fn offline_stage_accounts_for_every_assigned_role_and_never_counts_live_agents() -> Result<()> {
    let roster = Roster::parse(DEFAULT_ROSTER.as_bytes())?;
    let report = run_stage(&roster, 32, FIXTURE_CAP)?;
    assert_eq!(
        (
            report.configured_roles,
            report.assigned_roles,
            report.idle_roles
        ),
        (32, 24, 8)
    );
    assert_eq!(report.completed_mock_turns, 24);
    assert_eq!(report.live_reasoning_turns, 0);
    assert_eq!(report.live_matrix_accounts, 0);
    assert_eq!(report.peak_active_claims, FIXTURE_CAP);
    assert_eq!(report.rate_limit_signals, 1);
    assert_eq!(report.peer_batches.values().sum::<usize>(), 30);
    Ok(())
}

#[test]
fn full_ceiling_can_claim_all_assigned_roles_without_inventing_a_cooldown() -> Result<()> {
    let roster = Roster::parse(DEFAULT_ROSTER.as_bytes())?;
    let report = run_stage(&roster, 256, MAX_ACTIVE)?;
    assert_eq!(report.peak_active_claims, 192);
    assert_eq!(report.completed_mock_turns, report.assigned_roles);
    assert_eq!(report.rate_limit_signals, 0);
    Ok(())
}
