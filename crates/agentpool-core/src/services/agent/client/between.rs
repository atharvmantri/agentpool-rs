//! What stands between the client and a transport and sees every message.

use agent_client_protocol::{Channel, Client, ConnectTo, ConnectionDriver};
use futures_util::FutureExt as _;
use futures_util::future::{Either, select};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Side {
    Client,
    Agent,
}

impl Side {
    pub(super) fn other(self) -> Self {
        match self {
            Self::Client => Self::Agent,
            Self::Agent => Self::Client,
        }
    }
}

/// Put `carry` in front of a transport. It gets the client's and the agent's end, and carries the
/// messages between them until both have closed. If the agent's has, it must not wait for anything
/// before what came last is with the client.
pub(super) fn between<Carrying: Future<Output = ()> + Send + 'static>(
    transport: impl ConnectTo<Client>,
    carry: impl FnOnce(Channel, Channel) -> Carrying,
) -> (Channel, Option<ConnectionDriver>) {
    let (agent, transport) = transport.into_channel_and_future();
    let (outside, client) = Channel::duplex();
    let carrying = carry(client, agent);
    let driver = match transport {
        None => ConnectionDriver::new(carrying.map(Ok)),
        // Keeps the transport's own way to finish and to report how it ended.
        Some(transport) => transport.map_future(|transport| async move {
            futures_util::pin_mut!(carrying);
            // The messages go first: what the client has sent must be in the transport's queue
            // before that is closed.
            match select(carrying, transport).await {
                Either::Left(((), transport)) => transport.await,
                Either::Right((ended, carrying)) => {
                    // What the agent said last is still in the queue.
                    let _ = carrying.now_or_never();
                    ended
                }
            }
        }),
    };
    (outside, Some(driver))
}
