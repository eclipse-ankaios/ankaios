// Copyright (c) 2026 Elektrobit Automotive GmbH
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
use crate::grpc_api::{self, command_connection_server::CommandConnection};
use crate::grpc_middleware_error::GrpcMiddlewareError;
use crate::to_server::ToServerEnum;
use crate::to_server_proxy::{
    GRPCToServerStreaming, StreamTermination, forward_from_proto_to_ankaios,
};
use common::to_server_interface::ToServerInterface;
use common::{check_version_compatibility, to_server_interface};

use futures_core::Stream;
use std::pin::Pin;
use tokio::sync::mpsc::Sender;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};

#[derive(Debug)]
pub struct GRPCCommanderConnection {
    commander_senders: ClientSendersMap,
    to_ankaios_server: Sender<to_server_interface::ToServer>,
}

impl GRPCCommanderConnection {
    pub fn new(
        commander_senders: ClientSendersMap,
        to_ankaios_server: Sender<to_server_interface::ToServer>,
    ) -> Self {
        Self {
            commander_senders,
            to_ankaios_server,
        }
    }
}

#[tonic::async_trait]
impl CommandConnection for GRPCCommanderConnection {
    type ConnectCommandStream =
        Pin<Box<dyn Stream<Item = Result<grpc_api::FromServer, Status>> + Send + 'static>>;

    // [impl->swdd~grpc-client-connects-with-unique-commander-connection-name~1]
    async fn connect_command(
        &self,
        request: Request<tonic::Streaming<grpc_api::ToServer>>,
    ) -> Result<Response<Self::ConnectCommandStream>, Status> {
        let mut stream = request.into_inner();

        // [impl->swdd~grpc-commander-connection-creates-from-server-channel~1]
        let (new_sender, new_receiver) = tokio::sync::mpsc::channel::<
            Result<grpc_api::FromServer, tonic::Status>,
        >(common::CHANNEL_CAPACITY);

        let commander_connection_name = format!("commander-conn-{}", uuid::Uuid::new_v4());
        log::debug!("Connection to commander (name={commander_connection_name}) open.");

        let ankaios_tx = self.to_ankaios_server.clone();
        let commander_senders = self.commander_senders.clone();

        // The first_message must be a commander hello
        match stream
            .message()
            .await?
            .ok_or(Status::invalid_argument("Empty"))?
            .to_server_enum
            .ok_or(Status::invalid_argument("Empty"))?
        {
            ToServerEnum::CommanderHello(grpc_api::CommanderHello { protocol_version }) => {
                log::trace!("Received a hello from a commander application.");

                // [impl->swdd~grpc-commander-connection-checks-version-compatibility~1]
                check_version_compatibility(&protocol_version).map_err(|err| {
                    log::warn!("Refused commander connection due to unsupported version: '{protocol_version}'");
                    Status::failed_precondition(err)})?;

                // [impl->swdd~grpc-commander-connection-stores-from-server-channel-tx~1]
                self.commander_senders
                    .insert(&commander_connection_name, new_sender);
                // [impl->swdd~grpc-commander-connection-forwards-commands-to-server~1]
                let _x = tokio::spawn(async move {
                    let mut stream = GRPCToServerStreaming::new(stream);
                    let result = forward_from_proto_to_ankaios(
                        commander_connection_name.clone(),
                        &mut stream,
                        ankaios_tx.clone(),
                    )
                    .await;
                    if result.is_err() {
                        log::debug!(
                            "Connection to commander (name={commander_connection_name}) failed with {result:?}."
                        );
                    }
                    commander_senders.remove(&commander_connection_name);
                    send_commander_gone_if_no_goodbye(
                        commander_connection_name.clone(),
                        &result,
                        &ankaios_tx,
                    )
                    .await;
                    log::debug!(
                        "Connection to commander (name={commander_connection_name}) has been closed."
                    );
                });
                // [impl->swdd~grpc-commander-connection-responds-with-from-server-channel-rx~1]
                Ok(Response::new(Box::pin(ReceiverStream::new(new_receiver))))
            }
            _ => Err(Status::invalid_argument("No CommanderHello received.")),
        }
    }
}

// [impl->swdd~grpc-commander-connection-sends-commander-gone~1]
pub(crate) async fn send_commander_gone_if_no_goodbye(
    connection_name: String,
    stream_result: &Result<StreamTermination, GrpcMiddlewareError>,
    to_ankaios_server: &Sender<to_server_interface::ToServer>,
) {
    if matches!(stream_result, Ok(StreamTermination::Goodbye)) {
        return;
    }

    log::debug!(
        "Connection '{connection_name}' closed without a 'Goodbye'. Sending 'CommanderGone'."
    );
    if let Err(error) = to_ankaios_server.commander_gone(connection_name).await {
        log::error!("Could not inform server about gone commander: '{error}'");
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
    use super::send_commander_gone_if_no_goodbye;
    use crate::grpc_middleware_error::GrpcMiddlewareError;
    use crate::to_server_proxy::StreamTermination;

    use common::commands;
    use common::to_server_interface::ToServer;
    use tokio::sync::mpsc;

    const CONNECTION_NAME: &str = "commander-conn-1";

    // [utest->swdd~grpc-commander-connection-sends-commander-gone~1]
    #[tokio::test]
    async fn utest_send_commander_gone_if_no_goodbye_on_end_of_stream() {
        let (to_server, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);

        send_commander_gone_if_no_goodbye(
            CONNECTION_NAME.to_owned(),
            &Ok(StreamTermination::EndOfStream),
            &to_server,
        )
        .await;

        assert_eq!(
            server_rx.try_recv(),
            Ok(ToServer::CommanderGone(commands::CommanderGone {
                connection_name: CONNECTION_NAME.to_owned()
            }))
        );
    }

    // [utest->swdd~grpc-commander-connection-sends-commander-gone~1]
    #[tokio::test]
    async fn utest_send_commander_gone_if_no_goodbye_on_error() {
        let (to_server, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);

        send_commander_gone_if_no_goodbye(
            CONNECTION_NAME.to_owned(),
            &Err(GrpcMiddlewareError::ConnectionInterrupted(
                "connection reset".to_owned(),
            )),
            &to_server,
        )
        .await;

        assert_eq!(
            server_rx.try_recv(),
            Ok(ToServer::CommanderGone(commands::CommanderGone {
                connection_name: CONNECTION_NAME.to_owned()
            }))
        );
    }

    // [utest->swdd~grpc-commander-connection-sends-commander-gone~1]
    #[tokio::test]
    async fn utest_send_commander_gone_if_no_goodbye_skips_after_goodbye() {
        let (to_server, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);

        send_commander_gone_if_no_goodbye(
            CONNECTION_NAME.to_owned(),
            &Ok(StreamTermination::Goodbye),
            &to_server,
        )
        .await;

        assert!(server_rx.try_recv().is_err());
    }
}
