use crate::protocols::subspace_connection_limits::Behaviour;
use libp2p::connection_limits::ConnectionLimits;
use libp2p::swarm::{ConnectionId, FromSwarm, ListenError, ListenFailure, NetworkBehaviour};
use libp2p::{Multiaddr, PeerId};
use std::iter;
use std::net::{IpAddr, Ipv4Addr};

const LOCAL_ADDR: &str = "/ip4/127.0.0.1/tcp/30000";

fn remote_addr(last_octet: u8) -> Multiaddr {
    format!("/ip4/10.0.0.{last_octet}/tcp/40000")
        .parse()
        .unwrap()
}

fn new_behaviour(max_pending_incoming_per_source: u32, max_pending_incoming: usize) -> Behaviour {
    Behaviour::new(
        ConnectionLimits::default()
            .with_max_pending_incoming_per_source(Some(max_pending_incoming_per_source)),
        max_pending_incoming,
    )
}

fn pending(behaviour: &mut Behaviour, id: usize, remote_addr: &Multiaddr) -> bool {
    behaviour
        .handle_pending_inbound_connection(
            ConnectionId::new_unchecked(id),
            &LOCAL_ADDR.parse().unwrap(),
            remote_addr,
        )
        .is_ok()
}

fn established(behaviour: &mut Behaviour, id: usize, peer: PeerId, remote_addr: &Multiaddr) {
    behaviour
        .handle_established_inbound_connection(
            ConnectionId::new_unchecked(id),
            peer,
            &LOCAL_ADDR.parse().unwrap(),
            remote_addr,
        )
        .unwrap();
}

#[test]
fn global_pending_incoming_limit() {
    let mut behaviour = new_behaviour(8, 2);

    assert!(pending(&mut behaviour, 1, &remote_addr(1)));
    assert!(pending(&mut behaviour, 2, &remote_addr(2)));
    assert!(!pending(&mut behaviour, 3, &remote_addr(3)));

    let local_addr = LOCAL_ADDR.parse().unwrap();
    behaviour.on_swarm_event(FromSwarm::ListenFailure(ListenFailure {
        local_addr: &local_addr,
        send_back_addr: &remote_addr(1),
        error: &ListenError::Aborted,
        connection_id: ConnectionId::new_unchecked(1),
        peer_id: None,
    }));
    assert!(pending(&mut behaviour, 4, &remote_addr(3)));

    established(&mut behaviour, 2, PeerId::random(), &remote_addr(2));
    assert!(pending(&mut behaviour, 5, &remote_addr(4)));
    assert!(!pending(&mut behaviour, 6, &remote_addr(5)));
}

#[test]
fn allow_listed_ip_bypasses_only_global_limit() {
    let mut behaviour = new_behaviour(1, 1);

    assert!(pending(&mut behaviour, 1, &remote_addr(1)));
    assert!(!pending(&mut behaviour, 2, &remote_addr(2)));

    behaviour.add_to_incoming_allow_list(
        PeerId::random(),
        iter::once(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2))),
        1,
    );
    assert!(pending(&mut behaviour, 3, &remote_addr(2)));
    assert!(!pending(&mut behaviour, 4, &remote_addr(2)));
}

#[test]
fn allow_listed_peer_releases_pending_slots() {
    let mut behaviour = new_behaviour(1, 1);
    let peer = PeerId::random();
    // Peer's IP address is unknown, so the pending connection is counted towards limits
    behaviour.add_to_incoming_allow_list(peer, iter::empty(), 1);

    assert!(pending(&mut behaviour, 1, &remote_addr(1)));
    established(&mut behaviour, 1, peer, &remote_addr(1));

    assert!(pending(&mut behaviour, 2, &remote_addr(1)));
}
