// Copyright (c) 2023 Elektrobit Automotive GmbH
//
// This program and the accompanying materials are made available under the
// terms of the Apache License, Version 2.0 which is available at
// https://www.apache.org/licenses/LICENSE-2.0.
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS, WITHOUT
// WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied. See the
// License for the specific language governing permissions and limitations
// under the License.
//
// SPDX-License-Identifier: Apache-2.0

use crate::grpc_api::FromServer;
use common::std_extensions::IllegalStateResult;
use futures_core::Stream;
use futures_util::StreamExt;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::{
    mpsc::{Receiver, Sender, error::SendError},
    watch,
};
use tokio_stream::wrappers::ReceiverStream;
use tonic::Status;

type ResponseItem = Result<FromServer, Status>;
pub(crate) type ConnectionRetirement = watch::Receiver<()>;

#[derive(Debug, Clone)]
pub(crate) struct ClientSender {
    sender: Sender<ResponseItem>,
    retirement: ConnectionRetirement,
}

impl ClientSender {
    // [impl->swdd~grpc-retirement-unblocks-outbound-forwarding~1]
    pub(crate) async fn send(&self, message: ResponseItem) -> Result<(), SendError<ResponseItem>> {
        let mut retirement = self.retirement.clone();
        tokio::select! {
            biased;
            _ = retirement.changed() => Err(SendError(message)),
            permit = self.sender.reserve() => match permit {
                Ok(permit) => {
                    permit.send(message);
                    Ok(())
                }
                Err(_) => Err(SendError(message)),
            },
        }
    }

    #[cfg(test)]
    pub(crate) fn same_channel(&self, sender: &Sender<ResponseItem>) -> bool {
        self.sender.same_channel(sender)
    }
}

#[derive(Debug)]
struct ClientRegistration {
    outbound: ClientSender,
    // Only the map entry owns the watch sender. Removing it wakes all users of the stream.
    _retire_on_drop: watch::Sender<()>,
}

impl ClientRegistration {
    fn new(sender: Sender<ResponseItem>) -> Self {
        let (retire_on_drop, retirement) = watch::channel(());
        Self {
            outbound: ClientSender { sender, retirement },
            _retire_on_drop: retire_on_drop,
        }
    }
}

// [impl->swdd~grpc-retirement-unblocks-outbound-forwarding~1]
pub(crate) fn response_stream(
    receiver: Receiver<ResponseItem>,
    mut retirement: ConnectionRetirement,
) -> impl Stream<Item = ResponseItem> {
    ReceiverStream::new(receiver).take_until(async move {
        let _ = retirement.changed().await;
    })
}

#[derive(Debug, Clone)]
pub struct ClientSendersMap {
    client_senders: Arc<Mutex<HashMap<String, ClientRegistration>>>,
}

// Beside improving readability by hiding the lock steps, this trait helps improve the
// performance as it uses only the sync std::sync::Mutex.
// The get function here returns a clone of the sender eliminating the need to wait on
// the lock across the await of the send() of the sender.
//
// https://tokio.rs/tokio/tutorial/shared-state#on-using-stdsyncmutex
impl ClientSendersMap {
    pub fn new() -> Self {
        ClientSendersMap {
            client_senders: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub(crate) fn get(&self, name: &str) -> Option<ClientSender> {
        self.client_senders
            .lock()
            .unwrap_or_illegal_state()
            .get(name)
            .map(|entry| entry.outbound.clone())
    }

    pub(crate) fn insert(&self, name: &str, sender: Sender<ResponseItem>) -> ConnectionRetirement {
        self.insert_and_notify(name, sender, |replaced| {
            if replaced {
                log::warn!(
                    "Received a NEW hello from client {name}. Replacing sender for this client."
                );
            } else {
                log::trace!("Successfully added a new client sender.");
            }
        })
    }

    pub fn get_all_client_names(&self) -> Vec<String> {
        self.client_senders
            .lock()
            .unwrap_or_illegal_state()
            .keys()
            .cloned()
            .collect()
    }

    pub fn remove(&self, name: &str) {
        self.client_senders
            .lock()
            .unwrap_or_illegal_state()
            .remove(name);
    }

    /// Stores `sender` for `name` and calls `notify` while still holding the lock.
    /// `notify` receives `true` if a previously stored sender has been replaced.
    ///
    /// Holding the lock serializes the registration with [`Self::remove_own_and_notify`],
    /// so the notifications are queued in the same order as the registration changes.
    /// `notify` must therefore neither block nor await, e.g. it shall only use reserved permits.
    pub(crate) fn insert_and_notify(
        &self,
        name: &str,
        sender: Sender<ResponseItem>,
        notify: impl FnOnce(bool),
    ) -> ConnectionRetirement {
        let registration = ClientRegistration::new(sender);
        let retirement = registration.outbound.retirement.clone();
        let mut client_senders = self.client_senders.lock().unwrap_or_illegal_state();
        let replaced = client_senders
            .insert(name.to_owned(), registration)
            .is_some();
        notify(replaced);
        retirement
    }

    /// Removes the registration stored for `name` only if it belongs to `owner` and calls `notify`
    /// while still holding the lock. Returns `true` if the sender has been removed.
    ///
    /// A newer registration is kept and `notify` is not called.
    /// See [`Self::insert_and_notify`] for the constraints on `notify`.
    pub(crate) fn remove_own_and_notify(
        &self,
        name: &str,
        owner: &ConnectionRetirement,
        notify: impl FnOnce(),
    ) -> bool {
        self.with_own_registration(name, owner, |senders| {
            senders.remove(name);
            notify();
        })
    }

    // [impl->swdd~grpc-agent-connection-rejects-forwarding-from-replaced-stream~1]
    pub(crate) fn notify_if_current(
        &self,
        name: &str,
        owner: &ConnectionRetirement,
        notify: impl FnOnce(),
    ) -> bool {
        self.with_own_registration(name, owner, |_| notify())
    }

    fn with_own_registration(
        &self,
        name: &str,
        owner: &ConnectionRetirement,
        action: impl FnOnce(&mut HashMap<String, ClientRegistration>),
    ) -> bool {
        let mut client_senders = self.client_senders.lock().unwrap_or_illegal_state();
        if client_senders
            .get(name)
            .is_some_and(|entry| entry.outbound.retirement.same_channel(owner))
        {
            action(&mut client_senders);
            return true;
        }
        false
    }
}

impl Default for ClientSendersMap {
    fn default() -> Self {
        ClientSendersMap::new()
    }
}

//////////////////////////////////////////////////////////////////////////////
//                 ########  #######    #########  #########                //
//                    ##     ##        ##             ##                    //
//                    ##     #####     #########      ##                    //
//                    ##     ##                ##     ##                    //
//                    ##     #######   #########      ##                    //
//////////////////////////////////////////////////////////////////////////////

#[cfg(test)]
mod tests {
    use super::ClientSendersMap;
    use crate::grpc_api::FromServer;
    use tokio::sync::mpsc::Sender;
    use tonic::Status;

    fn create_test_sender() -> Sender<Result<FromServer, Status>> {
        tokio::sync::mpsc::channel::<Result<FromServer, Status>>(common::CHANNEL_CAPACITY).0
    }

    #[test]
    fn utest_client_senders_map_new_is_empty() {
        let senders = ClientSendersMap::new();
        assert!(senders.get_all_client_names().is_empty());
        assert!(senders.get("does_not_exist").is_none());
    }

    #[test]
    fn utest_client_senders_map_default_is_empty() {
        let senders = ClientSendersMap::default();
        assert!(senders.get_all_client_names().is_empty());
    }

    #[test]
    fn utest_client_senders_map_insert_and_get() {
        let senders = ClientSendersMap::new();
        senders.insert("name_1", create_test_sender());

        assert!(senders.get("name_1").is_some());
        assert!(senders.get("name_2").is_none());
    }

    #[test]
    fn utest_client_senders_map_insert_replaces_existing_entry() {
        let senders = ClientSendersMap::new();
        let first_sender = create_test_sender();
        let second_sender = create_test_sender();

        senders.insert("name_1", first_sender.clone());
        // inserting with the same name shall replace the previous sender
        senders.insert("name_1", second_sender.clone());

        assert_eq!(senders.get_all_client_names(), vec!["name_1".to_string()]);
        let stored_sender = senders.get("name_1").unwrap();
        assert!(stored_sender.same_channel(&second_sender));
        assert!(!stored_sender.same_channel(&first_sender));
    }

    #[test]
    fn utest_client_senders_map_get_all_client_names() {
        let senders = ClientSendersMap::new();
        senders.insert("name_1", create_test_sender());
        senders.insert("name_2", create_test_sender());

        let mut names = senders.get_all_client_names();
        names.sort();
        assert_eq!(names, vec!["name_1".to_string(), "name_2".to_string()]);
    }

    #[test]
    fn utest_client_senders_map_remove() {
        let senders = ClientSendersMap::new();
        senders.insert("name_1", create_test_sender());
        senders.insert("name_2", create_test_sender());

        senders.remove("name_1");

        assert!(senders.get("name_1").is_none());
        assert_eq!(senders.get_all_client_names(), vec!["name_2".to_string()]);
    }

    // [utest->swdd~grpc-agent-connection-serializes-registration-changes~1]
    #[test]
    fn utest_client_senders_map_insert_and_notify_reports_new_registration() {
        let senders = ClientSendersMap::new();
        let mut replaced = None;

        senders.insert_and_notify("name_1", create_test_sender(), |was_replaced| {
            replaced = Some(was_replaced)
        });

        assert_eq!(replaced, Some(false));
        assert!(senders.get("name_1").is_some());
    }

    // [utest->swdd~grpc-agent-connection-serializes-registration-changes~1]
    #[test]
    fn utest_client_senders_map_insert_and_notify_reports_replaced_registration() {
        let senders = ClientSendersMap::new();
        let new_sender = create_test_sender();
        senders.insert("name_1", create_test_sender());
        let mut replaced = None;

        senders.insert_and_notify("name_1", new_sender.clone(), |was_replaced| {
            replaced = Some(was_replaced)
        });

        assert_eq!(replaced, Some(true));
        assert!(senders.get("name_1").unwrap().same_channel(&new_sender));
    }

    // [utest->swdd~grpc-agent-connection-serializes-registration-changes~1]
    #[test]
    fn utest_client_senders_map_remove_own_and_notify_removes_own_sender() {
        let senders = ClientSendersMap::new();
        let owner = senders.insert("name_1", create_test_sender());
        let mut notified = false;

        assert!(senders.remove_own_and_notify("name_1", &owner, || notified = true));
        assert!(notified);
        assert!(senders.get("name_1").is_none());
    }

    // [utest->swdd~grpc-agent-connection-serializes-registration-changes~1]
    #[test]
    fn utest_client_senders_map_remove_own_and_notify_keeps_replacing_sender() {
        let senders = ClientSendersMap::new();
        let new_sender = create_test_sender();
        let old_owner = senders.insert("name_1", create_test_sender());
        senders.insert("name_1", new_sender.clone());
        let mut notified = false;

        assert!(!senders.remove_own_and_notify("name_1", &old_owner, || notified = true));
        assert!(!notified);
        assert!(senders.get("name_1").unwrap().same_channel(&new_sender));
    }

    // [utest->swdd~grpc-agent-connection-serializes-registration-changes~1]
    #[test]
    fn utest_client_senders_map_remove_own_and_notify_ignores_dropped_sender() {
        let senders = ClientSendersMap::new();
        let old_owner = senders.insert("name_1", create_test_sender());
        senders.remove("name_1");
        let stored_sender = create_test_sender();
        senders.insert("name_1", stored_sender.clone());
        let mut notified = false;

        assert!(!senders.remove_own_and_notify("name_1", &old_owner, || notified = true));
        assert!(!notified);
        assert!(senders.get("name_1").unwrap().same_channel(&stored_sender));
    }

    #[test]
    fn utest_client_senders_map_remove_non_existing_is_noop() {
        let senders = ClientSendersMap::new();
        senders.insert("name_1", create_test_sender());

        senders.remove("does_not_exist");

        assert_eq!(senders.get_all_client_names(), vec!["name_1".to_string()]);
    }
}
