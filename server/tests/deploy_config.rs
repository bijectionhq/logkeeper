//! The keeper config the deployment writes (deploy/terraform/logkeeper-cluster/keeper.sh,
//! checked against deploy/tests/keeper.example.json by deploy/tests/keeper-config.sh)
//! is one the keeper accepts: `logkeeper_server::Config` refuses unknown fields
//! and every IPv4 member address (R128).

use std::path::Path;

use logkeeper_server::Config;

#[test]
fn the_deployed_keeper_config_parses() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../deploy/tests/keeper.example.json");
    let config = Config::read(&path).expect("deploy/tests/keeper.example.json is a keeper Config");
    assert_eq!(config.keeper.to_string(), "3f2504e0-4f89-41d3-9a0c-0305e82c3301");
    assert_eq!(config.zone.as_str(), "eu-west-1a");
    assert_eq!(config.data, Path::new("/var/lib/logkeeper/data"));
    // IPv6 only (R128): one IPv6-only socket, metrics on IPv6 loopback.
    assert_eq!(config.listen, "[::]:5448".parse::<std::net::SocketAddr>().unwrap());
    assert_eq!(
        config.metrics_listen,
        Some("[::1]:9448".parse::<std::net::SocketAddr>().unwrap())
    );
    config.validate().expect("the deployed addresses are IPv6");
    let hints = config.hints.expect("the deployment advertises keepers");
    assert_eq!(hints.cell, "cell-a");
    assert_eq!(hints.bucket.as_deref(), Some("s3://cell-a-reg-111122223333-eu-west-1"));
    assert!(hints.directory.is_none());
    // The module advertises the interface's IPv6 address only (R128).
    assert_eq!(hints.advertise, ["[fd00::17]:5448"]);
    assert!(
        config.segment_expiry_secs * 1000 >= 60 * config.quiet_ms,
        "segment expiry is at least 60 × q"
    );
}
