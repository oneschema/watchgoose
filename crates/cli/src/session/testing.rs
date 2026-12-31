// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::{
    registry::testing::{TestRoot, block, runtime},
    root::Root,
};

pub(super) struct TestSession {
    pub(super) session: Session,
    pub(super) root: Arc<Root>,
    pub(super) test_root: TestRoot,
}

impl TestSession {
    pub(super) fn new() -> Self {
        Self::on(TestRoot::new())
    }

    pub(super) fn on(test_root: TestRoot) -> Self {
        let root = test_root.root.clone();
        let session = session(&test_root, EventSender::new().0);
        Self { session, root, test_root }
    }

    pub(super) fn answer(&mut self, request: Vec<Value>) -> Object {
        let mut messages =
            block(self.session.answer(&Value::Array(request))).into_messages();
        assert_eq!(messages.len(), 1, "{messages:?}");
        messages.remove(0)
    }
}

pub(super) fn session(test_root: &TestRoot, events: EventSender) -> Session {
    let (stop, _stop_requests) = StopRequest::new();
    let log = Log::start(&runtime(), Threshold::Off);
    let host = test_root.host(Mode::Daemon { stop, log, clients: ClientList::new().0 });
    let peer = Peer { client: Client::Owner, pid: None };
    Session::new(ClientId(1), host, peer, Caller::internal(), events)
}
