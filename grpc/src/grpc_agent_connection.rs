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

use crate::client_senders_map::{ClientSendersMap, ConnectionRetirement, response_stream};
use crate::grpc_api::{self, agent_connection_server::AgentConnection, to_server::ToServerEnum};
use crate::to_server_proxy::{GRPCToServerStreaming, forward_messages};

use ankaios_api::ank_base::Tags;
use common::check_version_compatibility;
use common::commands::{AgentGone, AgentHello};
use common::std_extensions::GracefulExitResult;
use common::to_server_interface::ToServer;

use futures_core::Stream;
use std::pin::Pin;
use tokio::sync::mpsc::Sender;
use tokio::sync::mpsc::error::SendError;
use tonic::transport::CertificateDer;
use tonic::{Request, Response, Status};

use x509_parser::certificate::X509Certificate;
use x509_parser::der_parser::asn1_rs::FromDer;
use x509_parser::extensions::GeneralName;

#[derive(Debug)]
pub struct GRPCAgentConnection {
    agent_senders: ClientSendersMap,
    to_ankaios_server: Sender<ToServer>,
}

impl GRPCAgentConnection {
    pub fn new(agent_senders: ClientSendersMap, to_ankaios_server: Sender<ToServer>) -> Self {
        Self {
            agent_senders,
            to_ankaios_server,
        }
    }
}

fn has_multiple_peer_certs(peer_certs: &[CertificateDer]) -> bool {
    peer_certs.len() > 1
}

#[tonic::async_trait]
impl AgentConnection for GRPCAgentConnection {
    type ConnectAgentStream =
        Pin<Box<dyn Stream<Item = Result<grpc_api::FromServer, Status>> + Send + 'static>>;

    // [impl->swdd~grpc-client-connects-with-agent-hello~1]
    async fn connect_agent(
        &self,
        request: Request<tonic::Streaming<grpc_api::ToServer>>,
    ) -> Result<Response<Self::ConnectAgentStream>, Status> {
        let mut sans: Vec<String> = vec![];
        if let Some(peer_certs) = &request.peer_certs() {
            if has_multiple_peer_certs(peer_certs) {
                return Err(Status::unauthenticated(
                    "Ambiguous agent certificates provided!",
                ));
            }

            let client_cert = &peer_certs[0];
            let client_cert = X509Certificate::from_der(client_cert.as_ref())
                .unwrap_or_exit("Could not parse certificate.")
                .1;
            log::info!("Client Subject: {}", client_cert.subject());
            let subject_alt_names = client_cert
                .subject_alternative_name()
                .unwrap_or_exit("Could not get subject alt names");

            if let Some(subject_alt_names) = subject_alt_names {
                sans = subject_alt_names
                    .value
                    .general_names
                    .iter()
                    .filter_map(|x| match x {
                        GeneralName::DNSName(v) => Some(v.to_string()),
                        _ => None,
                    })
                    .collect();
            } else {
                return Err(Status::unauthenticated(
                    "No subject alt names found in agent certificates!",
                ));
            }
            log::info!("Client SAN: {sans:?}");
        }

        let mut stream = request.into_inner();

        // [impl->swdd~grpc-agent-connection-creates-from-server-channel~1]
        let (new_agent_sender, new_agent_receiver) = tokio::sync::mpsc::channel::<
            Result<grpc_api::FromServer, tonic::Status>,
        >(common::CHANNEL_CAPACITY);

        let ankaios_tx = self.to_ankaios_server.clone();
        let agent_senders = self.agent_senders.clone();

        // The first_message must be an agent hello
        match stream
            .message()
            .await?
            .ok_or_else(invalid_argument_empty)?
            .to_server_enum
            .ok_or_else(invalid_argument_empty)?
        {
            ToServerEnum::AgentHello(grpc_api::AgentHello {
                agent_name,
                protocol_version,
                tags,
            }) => {
                log::trace!("Received a hello from '{agent_name}'");

                // [impl->swdd~grpc-agent-connection-checks-version-compatibility~1]
                check_version_compatibility(&protocol_version).map_err(|err| {
                    log::warn!("Refused connection from agent '{agent_name}' due to unsupported version: '{protocol_version}'");
                    Status::failed_precondition(err)})?;

                if sans.is_empty()
                    || sans.contains(&agent_name)
                    || sans.contains(&String::from("*"))
                {
                    let retirement = register_agent(
                        agent_name.clone(),
                        tags.unwrap_or_default(),
                        new_agent_sender,
                        &self.agent_senders,
                        &self.to_ankaios_server,
                    )
                    .await
                    .map_err(|error| {
                        log::error!("Could not register agent '{agent_name}': '{error}'");
                        Status::unavailable("The Ankaios server is not available.")
                    })?;

                    let mut retired = retirement.clone();
                    let owner = retirement.clone();
                    // [impl->swdd~grpc-agent-connection-forwards-commands-to-server~1]
                    let _x = tokio::spawn(async move {
                        let mut stream = GRPCToServerStreaming::new(stream);
                        let forward = forward_messages(
                            &agent_name,
                            &mut stream,
                            &ankaios_tx,
                            Some((&agent_senders, &owner)),
                        );
                        // [impl->swdd~grpc-agent-connection-rejects-forwarding-from-replaced-stream~1]
                        let result = tokio::select! {
                            biased;
                            _ = retired.changed() => return,
                            result = forward => result,
                        };
                        if let Err(error) = result {
                            log::warn!(
                                "Connection to agent '{agent_name}' interrupted with error: {error}"
                            );
                        }

                        handle_agent_stream_end(agent_name, &owner, &agent_senders, &ankaios_tx)
                            .await;
                    });

                    // [impl->swdd~grpc-agent-connection-responds-with-from-server-channel-rx~1]
                    Ok(Response::new(Box::pin(response_stream(
                        new_agent_receiver,
                        retirement,
                    ))))
                } else {
                    Err(Status::unauthenticated(format!(
                        "Agent name '{agent_name}' does not match SAN {sans:?} in agent certificates!"
                    )))
                }
            }
            _ => Err(Status::invalid_argument("No AgentHello received.")),
        }
    }
}

fn invalid_argument_empty() -> Status {
    Status::invalid_argument("Empty")
}

// [impl->swdd~grpc-agent-connection-serializes-registration-changes~1]
async fn register_agent(
    agent_name: String,
    tags: Tags,
    agent_sender: Sender<Result<grpc_api::FromServer, Status>>,
    agent_senders: &ClientSendersMap,
    to_ankaios_server: &Sender<ToServer>,
) -> Result<ConnectionRetirement, SendError<()>> {
    // Reserve the capacity for AgentGone and AgentHello before changing the registration.
    // If the registration is canceled while waiting, nothing has been changed yet.
    let mut permits = to_ankaios_server.reserve_many(2).await?;
    let agent_gone_permit = permits.next();
    let agent_hello_permit = permits.next();

    // [impl->swdd~grpc-agent-connection-stores-from-server-channel-tx~1]
    let retirement =
        agent_senders.insert_and_notify(&agent_name.clone(), agent_sender, |replaced| {
            // [impl->swdd~grpc-agent-connection-retires-replaced-registration~1]
            if replaced {
                log::info!(
                    "Agent '{agent_name}' connected again. Retiring its previous connection."
                );
                if let Some(permit) = agent_gone_permit {
                    permit.send(ToServer::AgentGone(AgentGone {
                        agent_name: agent_name.clone(),
                    }));
                }
            }

            // [impl->swdd~grpc-agent-connection-forwards-hello-to-ankaios-server~1]
            if let Some(permit) = agent_hello_permit {
                permit.send(ToServer::AgentHello(AgentHello { agent_name, tags }));
            }
        });
    Ok(retirement)
}

// [impl->swdd~grpc-agent-connection-sends-agent-gone~2]
// [impl->swdd~grpc-agent-connection-serializes-registration-changes~1]
async fn handle_agent_stream_end(
    agent_name: String,
    owner: &ConnectionRetirement,
    agent_senders: &ClientSendersMap,
    to_ankaios_server: &Sender<ToServer>,
) {
    // Reserve the capacity for AgentGone before changing the registration.
    let agent_gone_permit = to_ankaios_server.reserve().await;

    let is_own_registration_removed =
        agent_senders.remove_own_and_notify(&agent_name, owner, || match agent_gone_permit {
            Ok(permit) => permit.send(ToServer::AgentGone(AgentGone {
                agent_name: agent_name.clone(),
            })),
            Err(error) => log::error!("Could not inform server about gone agent: '{error}'"),
        });

    if is_own_registration_removed {
        log::trace!("The connection has been closed. Deleted the agent sender '{agent_name}'.");
    } else {
        log::debug!(
            "Connection of agent '{agent_name}' closed, but the agent is registered with a newer connection. Skipping 'AgentGone'."
        );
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
    use super::{handle_agent_stream_end, register_agent};
    use crate::client_senders_map::ClientSendersMap;
    use crate::grpc_api::FromServer;
    use crate::to_server_proxy::publish_message;

    use ankaios_api::ank_base::{CompleteStateRequest, Request, RequestContent, Tags};
    use ankaios_api::test_utils::fixtures;
    use common::commands::{AgentGone, AgentHello, Stop};
    use common::to_server_interface::ToServer;
    use std::time::Duration;
    use tokio::sync::mpsc::{self, Sender};
    use tonic::Status;

    fn generate_test_agent_sender() -> Sender<Result<FromServer, Status>> {
        mpsc::channel::<Result<FromServer, Status>>(common::CHANNEL_CAPACITY).0
    }

    fn agent_hello() -> ToServer {
        ToServer::AgentHello(AgentHello {
            agent_name: fixtures::AGENT_NAMES[0].to_owned(),
            tags: Tags::default(),
        })
    }

    fn agent_gone() -> ToServer {
        ToServer::AgentGone(AgentGone {
            agent_name: fixtures::AGENT_NAMES[0].to_owned(),
        })
    }

    // [utest->swdd~grpc-agent-connection-serializes-registration-changes~1]
    #[tokio::test]
    async fn utest_register_agent_new_agent_sends_only_agent_hello() {
        let (to_server, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);
        let agent_senders = ClientSendersMap::new();
        let agent_sender = generate_test_agent_sender();

        register_agent(
            fixtures::AGENT_NAMES[0].to_owned(),
            Tags::default(),
            agent_sender.clone(),
            &agent_senders,
            &to_server,
        )
        .await
        .unwrap();

        assert!(
            agent_senders
                .get(fixtures::AGENT_NAMES[0])
                .unwrap()
                .same_channel(&agent_sender)
        );
        assert_eq!(server_rx.try_recv(), Ok(agent_hello()));
        assert!(server_rx.try_recv().is_err());
    }

    // [utest->swdd~grpc-agent-connection-retires-replaced-registration~1]
    // [utest->swdd~grpc-agent-connection-serializes-registration-changes~1]
    #[tokio::test]
    async fn utest_register_agent_reconnect_retires_old_registration_first() {
        let (to_server, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);
        let agent_senders = ClientSendersMap::new();
        let new_agent_sender = generate_test_agent_sender();
        let old_owner =
            agent_senders.insert(fixtures::AGENT_NAMES[0], generate_test_agent_sender());

        register_agent(
            fixtures::AGENT_NAMES[0].to_owned(),
            Tags::default(),
            new_agent_sender.clone(),
            &agent_senders,
            &to_server,
        )
        .await
        .unwrap();

        assert!(
            agent_senders
                .get(fixtures::AGENT_NAMES[0])
                .unwrap()
                .same_channel(&new_agent_sender)
        );
        assert_eq!(server_rx.try_recv(), Ok(agent_gone()));
        assert_eq!(server_rx.try_recv(), Ok(agent_hello()));
        assert!(server_rx.try_recv().is_err());

        // the old stream exits after the reconnect
        handle_agent_stream_end(
            fixtures::AGENT_NAMES[0].to_owned(),
            &old_owner,
            &agent_senders,
            &to_server,
        )
        .await;

        // no duplicate AgentGone and the replacement sender is kept
        assert!(server_rx.try_recv().is_err());
        assert!(
            agent_senders
                .get(fixtures::AGENT_NAMES[0])
                .unwrap()
                .same_channel(&new_agent_sender)
        );
    }

    // [utest->swdd~grpc-agent-connection-sends-agent-gone~2]
    // [utest->swdd~grpc-agent-connection-serializes-registration-changes~1]
    #[tokio::test]
    async fn utest_handle_agent_stream_end_before_reconnect_sends_agent_gone_first() {
        let (to_server, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);
        let agent_senders = ClientSendersMap::new();
        let new_agent_sender = generate_test_agent_sender();
        let old_owner =
            agent_senders.insert(fixtures::AGENT_NAMES[0], generate_test_agent_sender());

        handle_agent_stream_end(
            fixtures::AGENT_NAMES[0].to_owned(),
            &old_owner,
            &agent_senders,
            &to_server,
        )
        .await;
        assert!(agent_senders.get(fixtures::AGENT_NAMES[0]).is_none());

        register_agent(
            fixtures::AGENT_NAMES[0].to_owned(),
            Tags::default(),
            new_agent_sender,
            &agent_senders,
            &to_server,
        )
        .await
        .unwrap();

        assert_eq!(server_rx.try_recv(), Ok(agent_gone()));
        assert_eq!(server_rx.try_recv(), Ok(agent_hello()));
        assert!(server_rx.try_recv().is_err());
    }

    // [utest->swdd~grpc-agent-connection-serializes-registration-changes~1]
    #[tokio::test]
    async fn utest_register_agent_canceled_while_reserving_keeps_old_registration() {
        // only one free slot, so reserving two slots for the reconnect has to wait
        let (to_server, mut server_rx) = mpsc::channel::<ToServer>(2);
        to_server.send(ToServer::Stop(Stop {})).await.unwrap();
        let agent_senders = ClientSendersMap::new();
        let old_agent_sender = generate_test_agent_sender();
        agent_senders.insert(fixtures::AGENT_NAMES[0], old_agent_sender.clone());

        let canceled_registration = tokio::time::timeout(
            Duration::from_millis(50),
            register_agent(
                fixtures::AGENT_NAMES[0].to_owned(),
                Tags::default(),
                generate_test_agent_sender(),
                &agent_senders,
                &to_server,
            ),
        )
        .await;
        assert!(canceled_registration.is_err());

        assert!(
            agent_senders
                .get(fixtures::AGENT_NAMES[0])
                .unwrap()
                .same_channel(&old_agent_sender)
        );
        assert_eq!(server_rx.try_recv(), Ok(ToServer::Stop(Stop {})));
        assert!(server_rx.try_recv().is_err());
    }

    // [utest->swdd~grpc-agent-connection-rejects-forwarding-from-replaced-stream~1]
    #[tokio::test]
    async fn utest_agent_replacement_rejects_request_already_waiting_for_queue_capacity() {
        let (to_server, mut server_rx) = mpsc::channel::<ToServer>(2);
        for _ in 0..2 {
            to_server.send(ToServer::Stop(Stop {})).await.unwrap();
        }
        let agent_name = fixtures::AGENT_NAMES[0];
        let agent_senders = ClientSendersMap::new();
        let owner = agent_senders.insert(agent_name, generate_test_agent_sender());
        let request = ToServer::Request(Request {
            request_id: format!("{agent_name}@workload@subscribe"),
            request_content: Some(RequestContent::CompleteStateRequest(CompleteStateRequest {
                field_mask: vec![],
                subscribe_for_events: true,
            })),
        });
        let mut replacement = std::pin::pin!(register_agent(
            agent_name.to_owned(),
            Tags::default(),
            generate_test_agent_sender(),
            &agent_senders,
            &to_server,
        ));
        let mut forwarding = std::pin::pin!(publish_message(
            agent_name,
            &to_server,
            Some((&agent_senders, &owner)),
            request,
        ));
        assert!(futures_util::poll!(&mut replacement).is_pending());
        assert!(futures_util::poll!(&mut forwarding).is_pending());

        assert_eq!(server_rx.try_recv(), Ok(ToServer::Stop(Stop {})));
        assert_eq!(server_rx.try_recv(), Ok(ToServer::Stop(Stop {})));
        replacement.await.unwrap();
        assert_eq!(server_rx.try_recv(), Ok(agent_gone()));
        assert_eq!(server_rx.try_recv(), Ok(agent_hello()));
        assert!(!forwarding.await.unwrap());
        assert!(server_rx.try_recv().is_err());
    }

    // [utest->swdd~grpc-agent-connection-sends-agent-gone~2]
    #[tokio::test]
    async fn utest_handle_agent_stream_end_removes_own_sender_and_sends_agent_gone() {
        let (to_server, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);
        let agent_senders = ClientSendersMap::new();
        let owner = agent_senders.insert(fixtures::AGENT_NAMES[0], generate_test_agent_sender());

        handle_agent_stream_end(
            fixtures::AGENT_NAMES[0].to_owned(),
            &owner,
            &agent_senders,
            &to_server,
        )
        .await;

        assert!(agent_senders.get(fixtures::AGENT_NAMES[0]).is_none());
        assert_eq!(server_rx.try_recv(), Ok(agent_gone()));
        assert!(server_rx.try_recv().is_err());
    }
}
