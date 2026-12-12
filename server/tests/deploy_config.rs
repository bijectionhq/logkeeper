//! The keeper config the deployment writes (deploy/terraform/logkeeper-cluster/keeper.sh,
//! checked against deploy/tests/keeper.example.json by deploy/tests/keeper-config.sh)
//! is one the keeper accepts: `logkeeper_server::Config` refuses unknown fields.

use std::path::Path;

use logkeeper_server::Config;

#[test]
fn the_deployed_keeper_config_parses() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../deploy/tests/keeper.example.json");
    let config = Config::read(&path).expect("deploy/tests/keeper.example.json is a keeper Config");
    assert_eq!(config.keeper.to_string(), "3f2504e0-4f89-41d3-9a0c-0305e82c3301");
    assert_eq!(config.zone.as_str(), "eu-west-1a");
    assert_eq!(config.data, Path::new("/var/lib/logkeeper/data"));
    // One dual-stack socket serves IPv4 and IPv6 (R109).
    assert_eq!(config.listen, "[::]:5448".parse::<std::net::SocketAddr>().unwrap());
    assert!(config.metrics_listen.is_some());
    let hints = config.hints.expect("the deployment advertises keepers");
    assert_eq!(hints.cell, "cell-a");
    assert_eq!(hints.bucket.as_deref(), Some("s3://cell-a-reg-111122223333-eu-west-1"));
    assert!(hints.directory.is_none());
    // A list of every address the keeper is reachable at: the module renders
    // its private IPv4 and its IPv6 address (dual-stack, R109).
    assert_eq!(hints.advertise, ["10.0.1.17:5448", "[fd00::17]:5448"]);
    assert!(config.extra_listen.is_empty());
    assert!(
        config.segment_expiry_secs * 1000 >= 60 * config.quiet_ms,
        "segment expiry is at least 60 × q"
    );
}
