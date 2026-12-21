use std::{collections::VecDeque, net::SocketAddr, time::Duration};

use tokio::{
    net::UdpSocket,
    task::JoinHandle,
    time::{Instant, sleep_until},
};

pub async fn start(server_addr: SocketAddr, one_way: Duration) -> (SocketAddr, JoinHandle<()>) {
    let bind = if server_addr.is_ipv6() {
        "[::1]:0"
    } else {
        "127.0.0.1:0"
    };
    let relay = UdpSocket::bind(bind).await.unwrap();
    let relay_addr = relay.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let mut client = None;
        let mut bytes = [0u8; 65536];
        let mut queue: VecDeque<(Instant, Vec<u8>, SocketAddr)> = VecDeque::new();
        loop {
            let wake = async {
                match queue.front() {
                    Some((deadline, _, _)) => sleep_until(*deadline).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                () = wake => {
                    let now = Instant::now();
                    while queue.front().is_some_and(|(deadline, _, _)| *deadline <= now) {
                        let (_, packet, target) = queue.pop_front().unwrap();
                        relay.send_to(&packet, target).await.unwrap();
                    }
                },
                result = relay.recv_from(&mut bytes) => {
                    let (n, source) = result.unwrap();
                    let target = if source == server_addr {
                        match client {
                            Some(client) => client,
                            None => continue,
                        }
                    } else {
                        client = Some(source);
                        server_addr
                    };
                    queue.push_back((Instant::now() + one_way, bytes[..n].to_vec(), target));
                },
            }
        }
    });
    (relay_addr, task)
}
