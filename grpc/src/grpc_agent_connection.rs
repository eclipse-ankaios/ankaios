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

use crate::client_senders_map::ClientSendersMap;
use crate::grpc_api::{self, agent_connection_server::AgentConnection, to_server::ToServerEnum};
use crate::to_server_proxy::{GRPCToServerStreaming, forward_from_proto_to_ankaios};

use common::check_version_compatibility;
use common::std_extensions::GracefulExitResult;
use common::to_server_interface::{ToServer, ToServerInterface};

use futures_core::Stream;
use std::pin::Pin;
use tokio::sync::mpsc::{Sender, WeakSender};
use tokio_stream::wrappers::ReceiverStream;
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
                    // [impl->swdd~grpc-agent-connection-stores-from-server-channel-tx~1]
                    self.agent_senders
                        .insert(&agent_name, new_agent_sender.to_owned());
                    // [impl->swdd~grpc-agent-connection-forwards-hello-to-ankaios-server~1]
                    if let Err(error) = self
                        .to_ankaios_server
                        .agent_hello(agent_name.clone(), tags.unwrap_or_default())
                        .await
                    {
                        log::error!("Could not send agent hello: '{error}'");
                    }

                    // A weak reference identifies this connection's registration without
                    // keeping the response stream to the agent open.
                    let own_agent_sender = new_agent_sender.downgrade();
                    // [impl->swdd~grpc-agent-connection-forwards-commands-to-server~1]
                    let _x = tokio::spawn(async move {
                        let mut stream = GRPCToServerStreaming::new(stream);
                        if let Err(error) = forward_from_proto_to_ankaios(
                            agent_name.clone(),
                            &mut stream,
                            ankaios_tx.clone(),
                        )
                        .await
                        {
                            log::warn!(
                                "Connection to agent '{agent_name}' interrupted with error: {error}"
                            );
                        }

                        handle_agent_stream_end(
                            agent_name,
                            &own_agent_sender,
                            &agent_senders,
                            &ankaios_tx,
                        )
                        .await;
                    });
                } else {
                    return Err(Status::unauthenticated(format!(
                        "Agent name '{agent_name}' does not match SAN {sans:?} in agent certificates!"
                    )));
                }
                Ok(Response::new(Box::pin(ReceiverStream::new(
                    new_agent_receiver,
                ))))
            }
            _ => Err(Status::invalid_argument("No AgentHello received.")),
        }

        // [impl->swdd~grpc-agent-connection-responds-with-from-server-channel-rx~1]
    }
}

fn invalid_argument_empty() -> Status {
    Status::invalid_argument("Empty")
}

// [impl->swdd~grpc-agent-connection-sends-agent-gone~2]
async fn handle_agent_stream_end(
    agent_name: String,
    own_agent_sender: &WeakSender<Result<grpc_api::FromServer, Status>>,
    agent_senders: &ClientSendersMap,
    to_ankaios_server: &Sender<ToServer>,
) {
    let is_own_registration_removed = own_agent_sender
        .upgrade()
        .is_some_and(|sender| agent_senders.remove_if_same_channel(&agent_name, &sender));

    if !is_own_registration_removed {
        log::debug!(
            "Connection of agent '{agent_name}' closed, but the agent is registered with a newer connection. Skipping 'AgentGone'."
        );
        return;
    }

    log::trace!("The connection has been closed. Deleted the agent sender '{agent_name}'.");
    if let Err(error) = to_ankaios_server.agent_gone(agent_name).await {
        log::error!("Could not inform server about gone agent: '{error}'");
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
    use super::handle_agent_stream_end;
    use crate::client_senders_map::ClientSendersMap;
    use crate::grpc_api::FromServer;

    use ankaios_api::test_utils::fixtures;
    use common::commands;
    use common::to_server_interface::ToServer;
    use tokio::sync::mpsc::{self, Sender};
    use tonic::Status;

    fn generate_test_agent_sender() -> Sender<Result<FromServer, Status>> {
        mpsc::channel::<Result<FromServer, Status>>(common::CHANNEL_CAPACITY).0
    }

    // [utest->swdd~grpc-agent-connection-sends-agent-gone~2]
    #[tokio::test]
    async fn utest_handle_agent_stream_end_removes_own_sender_and_sends_agent_gone() {
        let (to_server, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);
        let agent_senders = ClientSendersMap::new();
        let agent_sender = generate_test_agent_sender();
        agent_senders.insert(fixtures::AGENT_NAMES[0], agent_sender.clone());

        handle_agent_stream_end(
            fixtures::AGENT_NAMES[0].to_owned(),
            &agent_sender.downgrade(),
            &agent_senders,
            &to_server,
        )
        .await;

        assert!(agent_senders.get(fixtures::AGENT_NAMES[0]).is_none());
        assert_eq!(
            server_rx.try_recv(),
            Ok(ToServer::AgentGone(commands::AgentGone {
                agent_name: fixtures::AGENT_NAMES[0].to_owned()
            }))
        );
    }

    // [utest->swdd~grpc-agent-connection-sends-agent-gone~2]
    #[tokio::test]
    async fn utest_handle_agent_stream_end_keeps_reconnected_agent() {
        let (to_server, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);
        let agent_senders = ClientSendersMap::new();
        let old_agent_sender = generate_test_agent_sender();
        let new_agent_sender = generate_test_agent_sender();
        agent_senders.insert(fixtures::AGENT_NAMES[0], old_agent_sender.clone());
        // the agent reconnects before the old stream is closed
        agent_senders.insert(fixtures::AGENT_NAMES[0], new_agent_sender.clone());

        handle_agent_stream_end(
            fixtures::AGENT_NAMES[0].to_owned(),
            &old_agent_sender.downgrade(),
            &agent_senders,
            &to_server,
        )
        .await;

        assert!(
            agent_senders
                .get(fixtures::AGENT_NAMES[0])
                .unwrap()
                .same_channel(&new_agent_sender)
        );
        assert!(server_rx.try_recv().is_err());
    }
}
