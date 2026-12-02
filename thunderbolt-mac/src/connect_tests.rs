use super::{establish, ui::Ui, Trust, BULK_PORT};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::thread;

const V4: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const V6: IpAddr = IpAddr::V6(Ipv6Addr::LOCALHOST);

fn sockets(ip: IpAddr) -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind((ip, 0)).unwrap();
    let mini = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    (listener.accept().unwrap().0, mini)
}

fn paired() -> (Trust, Trust) {
    let book = Trust::ephemeral("book").unwrap();
    let mini = Trust::ephemeral("mini").unwrap();
    let (server, client) = sockets(V4);
    thread::scope(|s| {
        let first = s.spawn(|| book.pair_server(server, |_| true).unwrap());
        mini.pair_client(client, |_| true).unwrap();
        first.join().unwrap();
    });
    (book, mini)
}

#[test]
fn same_pins_reconnect_over_v6_and_v4_with_both_lanes_authenticated() {
    let (book, mini) = paired();
    for ip in [V6, V4] {
        let (bs, ms) = sockets(ip);
        let (bb, mb) = sockets(ip);
        let (mut b, mut m) = thread::scope(|s| {
            let server = s.spawn(|| establish(true, bs, |_| Ok(bb), &book, &Ui::default()));
            let mini = establish(
                false,
                ms,
                |peer| {
                    assert_eq!((peer.ip(), peer.port()), (ip, BULK_PORT));
                    Ok(mb)
                },
                &mini,
                &Ui::default(),
            )
            .unwrap();
            (server.join().unwrap().unwrap(), mini)
        });
        b.ctl.send(b"input-on-new-session").unwrap();
        assert_eq!(m.ctl.recv().unwrap(), b"input-on-new-session");
        m.bulk.send(b"file-on-bound-lane").unwrap();
        assert_eq!(b.bulk.recv().unwrap(), b"file-on-bound-lane");
    }
}

#[test]
fn bulk_cannot_switch_address_family_after_control_authentication() {
    let ip = "fe80::abcd".parse().unwrap();
    let target =
        |zone, flow| super::bulk_target(std::net::SocketAddrV6::new(ip, 42, flow, zone).into());
    assert_eq!(target(7, 1), target(7, 2));
    assert_ne!(target(7, 1), target(8, 1));
    let (book, mini) = paired();
    let (bs, ms) = sockets(V6);
    let (bb, mb) = sockets(V4);
    thread::scope(|s| {
        let server = s.spawn(|| establish(true, bs, |_| Ok(bb), &book, &Ui::default()));
        let mini = establish(false, ms, |_| Ok(mb), &mini, &Ui::default());
        for result in [mini, server.join().unwrap()] {
            assert_eq!(
                result.err().unwrap().to_string(),
                "bulk peer address mismatch"
            );
        }
    });
}

// Independently replay the four-byte header, session binding and final ACK
// used by the shipped IPv4-only peers. Both roles must work after the upgrade.
#[test]
fn ipv4_only_peer_can_be_either_book_or_mini() {
    let (book, mini) = paired();
    for new_book in [true, false] {
        let (new_ctl, mut old_ctl) = sockets(V4);
        let (new_bulk, old_bulk) = sockets(V4);
        let (new_trust, old_trust) = if new_book {
            (&book, &mini)
        } else {
            (&mini, &book)
        };
        thread::scope(|s| {
            let new = s.spawn(|| {
                establish(
                    new_book,
                    new_ctl,
                    |_| Ok(new_bulk),
                    new_trust,
                    &Ui::default(),
                )
            });
            let header = *b"TK\x01\x01";
            old_ctl.write_all(&header).unwrap();
            let mut received = [0u8; 4];
            old_ctl.read_exact(&mut received).unwrap();
            assert_eq!(received, header);
            let (mut control, mut bulk) = if new_book {
                let mut ctl = old_trust.client(old_ctl).unwrap();
                let id = ctl.recv().unwrap();
                assert!(id.len() == 64 && id.iter().all(|x| x.is_ascii_hexdigit()));
                let mut bulk = old_trust.client(old_bulk).unwrap();
                bulk.send(&id).unwrap();
                assert_eq!(ctl.recv().unwrap(), b"lanes-ready/1");
                (ctl, bulk)
            } else {
                let mut ctl = old_trust.server(old_ctl).unwrap();
                let id = [b'7'; 64];
                ctl.send(&id).unwrap();
                let mut bulk = old_trust.server(old_bulk).unwrap();
                assert_eq!(bulk.recv().unwrap(), id);
                ctl.send(b"lanes-ready/1").unwrap();
                (ctl, bulk)
            };
            let mut new = new.join().unwrap().unwrap();
            new.ctl.send(b"direction").unwrap();
            assert_eq!(control.recv().unwrap(), b"direction");
            bulk.send(b"payload").unwrap();
            assert_eq!(new.bulk.recv().unwrap(), b"payload");
        });
    }
}
