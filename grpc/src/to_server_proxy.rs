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

use crate::ankaios_streaming::GRPCStreaming;
use crate::grpc_api::{self, to_server::ToServerEnum};
use crate::grpc_middleware_error::GrpcMiddlewareError;

use ankaios_api::ank_base::{
    LogsStopResponse, Request, UpdateStateDryRunRequest, UpdateStateRequest,
    request::RequestContent,
};
use common::commands;
use common::request_id_prepending::prepend_request_id;
use common::to_server_interface::{ToServer, ToServerInterface, ToServerReceiver, ToServerSender};

use async_trait::async_trait;
use tokio::sync::mpsc::Sender;
use tonic::Streaming;

pub struct GRPCToServerStreaming {
    inner: Streaming<grpc_api::ToServer>,
}

impl GRPCToServerStreaming {
    pub fn new(inner: Streaming<grpc_api::ToServer>) -> Self {
        GRPCToServerStreaming { inner }
    }
}

#[async_trait]
impl GRPCStreaming<grpc_api::ToServer> for GRPCToServerStreaming {
    async fn message(&mut self) -> Result<Option<grpc_api::ToServer>, tonic::Status> {
        self.inner.message().await
    }
}

/// Describes how a forwarded `ToServer` stream ended without an error.
#[derive(Debug, PartialEq, Eq)]
pub enum StreamTermination {
    /// The client sent a `Goodbye` which has already been forwarded to the server.
    Goodbye,
    /// The stream ended without a preceding `Goodbye`.
    EndOfStream,
}

// [impl->swdd~grpc-agent-connection-forwards-commands-to-server~1]
pub async fn forward_from_proto_to_ankaios(
    agent_name: String,
    grpc_streaming: &mut impl GRPCStreaming<grpc_api::ToServer>,
    sink: ToServerSender,
) -> Result<StreamTermination, GrpcMiddlewareError> {
    while let Some(message) = grpc_streaming.message().await? {
        log::trace!("REQUEST={message:?}");

        match message
            .to_server_enum
            .ok_or(GrpcMiddlewareError::ReceiveError(
                "Missing to_server".to_string(),
            ))? {
            ToServerEnum::Request(Request {
                request_id,
                request_content,
            }) => {
                log::debug!("Received Request from '{agent_name}'");

                // [impl->swdd~agent-adds-workload-prefix-id-control-interface-request~1]
                let request_id = prepend_request_id(request_id.as_ref(), agent_name.as_ref());
                match request_content.ok_or(GrpcMiddlewareError::ConversionError(format!(
                    "Request content empty for request ID: '{request_id}'"
                )))? {
                    RequestContent::UpdateStateRequest(update_state_request) => {
                        let UpdateStateRequest {
                            new_state,
                            update_mask,
                        } = *update_state_request;
                        log::debug!("Received UpdateStateRequest from '{agent_name}'");
                        match new_state {
                            Some(new_state) => {
                                sink.update_state(request_id, new_state, update_mask)
                                    .await?;
                            }
                            None => {
                                return Err(GrpcMiddlewareError::ConversionError(
                                    "No CompleteState for forwarding.".to_string(),
                                ));
                            }
                        }
                    }
                    RequestContent::UpdateStateDryRunRequest(update_state_dry_run_request) => {
                        let UpdateStateDryRunRequest {
                            new_state,
                            update_mask,
                        } = *update_state_dry_run_request;
                        log::debug!("Received UpdateStateDryRunRequest from '{agent_name}'");
                        match new_state {
                            Some(new_state) => {
                                sink.update_state_dry_run(request_id, new_state, update_mask)
                                    .await?;
                            }
                            None => {
                                return Err(GrpcMiddlewareError::ConversionError(
                                    "No CompleteState for forwarding.".to_string(),
                                ));
                            }
                        }
                    }
                    RequestContent::CompleteStateRequest(complete_state_request) => {
                        log::trace!("Received RequestCompleteState from '{agent_name}'");

                        sink.request_complete_state(request_id, complete_state_request)
                            .await?;
                    }
                    RequestContent::LogsRequest(logs_request) => {
                        log::trace!("Received LogsRequest from '{agent_name}'");
                        sink.logs_request(request_id, logs_request).await?;
                    }
                    RequestContent::LogsCancelRequest(_logs_stop_request) => {
                        log::trace!("Received LogsCancelRequest from '{agent_name}'");
                        sink.logs_cancel_request(request_id).await?;
                    }
                    RequestContent::EventsCancelRequest(_event_cancel_request) => {
                        log::trace!("Received EventsCancelRequest from '{agent_name}'");
                        sink.event_cancel_request(request_id).await?;
                    }
                }
            }

            ToServerEnum::UpdateWorkloadState(update_workload_state) => {
                log::trace!("Received UpdateWorkloadState from '{agent_name}'");

                sink.update_workload_state(
                    update_workload_state
                        .workload_states
                        .into_iter()
                        .filter_map(|x| x.try_into().ok())
                        .collect(),
                )
                .await?;
            }

            ToServerEnum::Goodbye(_goodbye) => {
                log::trace!("Received Goodbye from '{agent_name}'. Stopping the control loop.");
                sink.goodbye(agent_name).await?;
                return Ok(StreamTermination::Goodbye);
            }

            ToServerEnum::AgentLoadStatus(agent_load_status) => {
                log::trace!(
                    "Received AgentLoadStatus from {}",
                    agent_load_status.agent_name
                );
                sink.agent_load_status(agent_load_status.into()).await?;
            }

            ToServerEnum::LogEntriesResponse(log_entries_response) => {
                log::trace!("Received LogEntriesResponse from '{agent_name}'");
                if let Some(logs_response_object) = log_entries_response.log_entries_response {
                    sink.log_entries_response(
                        log_entries_response.request_id,
                        logs_response_object,
                    )
                    .await?;
                } else {
                    log::warn!(
                        "Received a LogEntriesResponse from '{agent_name}' without actual data"
                    );
                }
            }

            ToServerEnum::LogsStopResponse(logs_stop_response) => {
                log::trace!("Received LogsStopResponse from '{agent_name}'");

                if let Some(logs_stop_response_object) = logs_stop_response.logs_stop_response {
                    sink.logs_stop_response(
                        logs_stop_response.request_id,
                        logs_stop_response_object,
                    )
                    .await?;
                } else {
                    log::warn!(
                        "Received a LogsStopResponse from '{agent_name}' without actual data"
                    );
                }
            }

            ToServerEnum::AgentHello(agent_hello) => {
                log::warn!(
                    "Received unexpected AgentHello from '{}'.",
                    agent_hello.agent_name
                );
            }

            ToServerEnum::CommanderHello(_) => {
                log::warn!("Received unexpected CommanderHello.");
            }
        }
    }
    Ok(StreamTermination::EndOfStream)
}

// [impl->swdd~grpc-client-forwards-commands-to-grpc-agent-connection~1]
pub async fn forward_from_ankaios_to_proto(
    grpc_tx: Sender<grpc_api::ToServer>,
    server_rx: &mut ToServerReceiver,
) -> Result<(), GrpcMiddlewareError> {
    while let Some(x) = server_rx.recv().await {
        match x {
            ToServer::Request(request) => {
                log::trace!("Received Request from agent");
                grpc_tx
                    .send(grpc_api::ToServer {
                        to_server_enum: Some(ToServerEnum::Request(request)),
                    })
                    .await?;
            }
            ToServer::UpdateWorkloadState(method_obj) => {
                log::trace!("Received UpdateWorkloadState from agent");

                grpc_tx
                    .send(grpc_api::ToServer {
                        to_server_enum: Some(
                            grpc_api::to_server::ToServerEnum::UpdateWorkloadState(
                                commands::UpdateWorkloadState {
                                    workload_states: method_obj.workload_states,
                                }
                                .into(),
                            ),
                        ),
                    })
                    .await?;
            }
            ToServer::Stop(_method_obj) => {
                log::debug!("Received Stop from agent");
                // TODO: handle the call
                break;
            }
            ToServer::AgentHello(_) => {
                panic!("AgentHello was not expected at this point.");
            }

            ToServer::AgentLoadStatus(status) => {
                log::trace!("Received AgentResource from agent {}", status.agent_name);
                grpc_tx
                    .send(grpc_api::ToServer {
                        to_server_enum: Some(grpc_api::to_server::ToServerEnum::AgentLoadStatus(
                            commands::AgentLoadStatus {
                                agent_name: status.agent_name,
                                cpu_usage: status.cpu_usage,
                                free_memory: status.free_memory,
                            }
                            .into(),
                        )),
                    })
                    .await?;
            }

            ToServer::AgentGone(_) => {
                panic!("AgentGone internal messages is not intended to be sent over the network");
            }

            ToServer::LogEntriesResponse(request_id, log_entries_response) => {
                log::trace!("Received LogEntriesResponse for '{request_id}'");
                grpc_tx
                    .send(grpc_api::ToServer {
                        to_server_enum: Some(
                            grpc_api::to_server::ToServerEnum::LogEntriesResponse(
                                grpc_api::LogEntriesResponse {
                                    request_id,
                                    log_entries_response: Some(log_entries_response),
                                },
                            ),
                        ),
                    })
                    .await?;
            }

            ToServer::LogsStopResponse(request_id, logs_stop_response) => {
                log::trace!("Received LogsStopResponse for '{request_id}'");
                grpc_tx
                    .send(grpc_api::ToServer {
                        to_server_enum: Some(grpc_api::to_server::ToServerEnum::LogsStopResponse(
                            grpc_api::LogsStopResponse {
                                request_id,
                                logs_stop_response: Some(LogsStopResponse {
                                    workload_name: logs_stop_response.workload_name,
                                }),
                            },
                        )),
                    })
                    .await?;
            }

            ToServer::Goodbye(_) => {
                panic!("Goodbye was not expected at this point.");
            }

            ToServer::CommanderGone(_) => {
                panic!(
                    "CommanderGone internal messages is not intended to be sent over the network"
                );
            }
        }
    }

    grpc_tx
        .send(grpc_api::ToServer {
            to_server_enum: Some(grpc_api::to_server::ToServerEnum::Goodbye(
                crate::grpc_api::Goodbye {},
            )),
        })
        .await?;
    grpc_tx.closed().await;

    Ok(())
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
    use super::{
        GRPCStreaming, StreamTermination, forward_from_ankaios_to_proto,
        forward_from_proto_to_ankaios,
    };
    use crate::grpc_api::{self, to_server::ToServerEnum};
    use crate::grpc_middleware_error::GrpcMiddlewareError;

    use ankaios_api::ank_base::{
        CompleteState, CompleteStateRequest, ExecutionStateSpec, LogEntriesResponse, LogEntry,
        LogsCancelRequest, LogsRequest, LogsStopResponse, Request, RequestContent,
        UpdateStateDryRunRequest, UpdateStateRequest, WorkloadInstanceName, WorkloadState,
    };
    use ankaios_api::test_utils::{
        fixtures, generate_test_complete_state, generate_test_workload_named,
        generate_test_workload_state_with_agent,
    };

    use common::commands;
    use common::to_server_interface::{ToServer, ToServerInterface};

    use async_trait::async_trait;
    use std::collections::LinkedList;
    use tokio::sync::mpsc;

    #[derive(Default, Clone)]
    struct MockGRPCToServerStreaming {
        msgs: LinkedList<Option<grpc_api::ToServer>>,
    }
    impl MockGRPCToServerStreaming {
        fn new(msgs: LinkedList<Option<grpc_api::ToServer>>) -> Self {
            MockGRPCToServerStreaming { msgs }
        }
    }
    #[async_trait]
    impl GRPCStreaming<grpc_api::ToServer> for MockGRPCToServerStreaming {
        async fn message(&mut self) -> Result<Option<grpc_api::ToServer>, tonic::Status> {
            if let Some(msg) = self.msgs.pop_front() {
                Ok(msg)
            } else {
                Err(tonic::Status::new(tonic::Code::Unknown, "test"))
            }
        }
    }

    const LOG_MESSAGE_1: &str = "message_1";
    const LOG_MESSAGE_2: &str = "message_2";

    // [utest->swdd~grpc-client-forwards-commands-to-grpc-agent-connection~1]
    #[tokio::test]
    async fn utest_to_server_command_forward_from_ankaios_to_proto_agent_resources() {
        let (server_tx, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);
        let (grpc_tx, mut grpc_rx) = mpsc::channel::<grpc_api::ToServer>(common::CHANNEL_CAPACITY);

        let agent_load_status = commands::AgentLoadStatus {
            agent_name: fixtures::AGENT_NAMES[0].to_string(),
            cpu_usage: fixtures::CPU_USAGE_SPEC,
            free_memory: fixtures::FREE_MEMORY_SPEC,
        };

        let agent_resource_result = server_tx.agent_load_status(agent_load_status.clone()).await;
        assert!(agent_resource_result.is_ok());

        tokio::spawn(async move {
            let _ = forward_from_ankaios_to_proto(grpc_tx, &mut server_rx).await;
        });

        // The receiver in the agent receives the message and terminates the infinite waiting-loop.
        drop(server_tx);

        let result = grpc_rx.recv().await.unwrap();

        let expected = ToServerEnum::AgentLoadStatus(grpc_api::AgentLoadStatus {
            agent_name: fixtures::AGENT_NAMES[0].to_string(),
            cpu_usage: Some(fixtures::CPU_USAGE_SPEC.into()),
            free_memory: Some(fixtures::FREE_MEMORY_SPEC.into()),
        });

        assert_eq!(result.to_server_enum, Some(expected));
    }

    // [utest->swdd~grpc-agent-connection-forwards-commands-to-server~1]
    #[tokio::test]
    async fn utest_to_server_command_forward_from_proto_to_ankaios_agent_resources() {
        let agent_load_status = common::commands::AgentLoadStatus {
            agent_name: fixtures::AGENT_NAMES[0].to_string(),
            cpu_usage: fixtures::CPU_USAGE_SPEC,
            free_memory: fixtures::FREE_MEMORY_SPEC,
        };

        let (server_tx, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);

        let mut mock_grpc_ex_request_streaming =
            MockGRPCToServerStreaming::new(LinkedList::from([
                Some(grpc_api::ToServer {
                    to_server_enum: Some(ToServerEnum::AgentLoadStatus(
                        agent_load_status.clone().into(),
                    )),
                }),
                None,
            ]));

        // forwards from proto to ankaios
        let forward_result = forward_from_proto_to_ankaios(
            fixtures::AGENT_NAMES[0].to_string(),
            &mut mock_grpc_ex_request_streaming,
            server_tx,
        )
        .await;

        assert!(forward_result.is_ok());

        let result = server_rx.recv().await.unwrap();

        let expected = ToServer::AgentLoadStatus(agent_load_status);

        assert_eq!(result, expected);
    }

    // [utest->swdd~grpc-client-forwards-commands-to-grpc-agent-connection~1]
    #[tokio::test]
    async fn utest_to_server_command_forward_from_ankaios_to_proto_update_workload() {
        let (server_tx, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);
        let (grpc_tx, mut grpc_rx) = mpsc::channel::<grpc_api::ToServer>(common::CHANNEL_CAPACITY);

        let workload_named = generate_test_workload_named(); //.name(vars::WORKLOAD_NAMES[0]);
        let input_state: CompleteState = generate_test_complete_state(vec![workload_named]).into();
        let update_mask = vec!["bla".into()];

        // As the channel capacity is big enough the await is satisfied right away
        let update_state_result = server_tx
            .update_state(
                fixtures::REQUEST_ID.to_owned(),
                input_state.clone(),
                update_mask.clone(),
            )
            .await;
        assert!(update_state_result.is_ok());

        tokio::spawn(async move {
            let _ = forward_from_ankaios_to_proto(grpc_tx, &mut server_rx).await;
        });

        // The receiver in the agent receives the message and terminates the infinite waiting-loop.
        drop(server_tx);

        let result = grpc_rx.recv().await.unwrap();

        assert!(matches!(
            result.to_server_enum,
            Some(ToServerEnum::Request(Request{request_id, request_content: Some(RequestContent::UpdateStateRequest(update_state_request))}))
            if request_id == fixtures::REQUEST_ID && update_state_request.new_state == Some(input_state) && update_state_request.update_mask == update_mask));
    }

    // [utest->swdd~grpc-client-forwards-commands-to-grpc-agent-connection~1]
    #[tokio::test]
    async fn utest_to_server_command_forward_from_ankaios_to_proto_update_workload_dry_run() {
        let (server_tx, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);
        let (grpc_tx, mut grpc_rx) = mpsc::channel::<grpc_api::ToServer>(common::CHANNEL_CAPACITY);

        let workload_named = generate_test_workload_named();
        let input_state: CompleteState = generate_test_complete_state(vec![workload_named]).into();
        let update_mask = vec!["bla".into()];

        // As the channel capacity is big enough the await is satisfied right away
        let update_state_result = server_tx
            .update_state_dry_run(
                fixtures::REQUEST_ID.to_owned(),
                input_state.clone(),
                update_mask.clone(),
            )
            .await;
        assert!(update_state_result.is_ok());

        tokio::spawn(async move {
            let _ = forward_from_ankaios_to_proto(grpc_tx, &mut server_rx).await;
        });

        // The receiver in the agent receives the message and terminates the infinite waiting-loop.
        drop(server_tx);

        let result = grpc_rx.recv().await.unwrap();

        assert!(matches!(
            result.to_server_enum,
            Some(ToServerEnum::Request(Request{request_id, request_content: Some(RequestContent::UpdateStateDryRunRequest(update_state_request))}))
            if request_id == fixtures::REQUEST_ID && update_state_request.new_state == Some(input_state) && update_state_request.update_mask == update_mask));
    }

    // [utest->swdd~grpc-client-forwards-commands-to-grpc-agent-connection~1]
    #[tokio::test]
    async fn utest_to_server_command_forward_from_ankaios_to_proto_update_workload_state() {
        let (server_tx, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);
        let (grpc_tx, mut grpc_rx) = mpsc::channel::<grpc_api::ToServer>(common::CHANNEL_CAPACITY);

        let wl_state = generate_test_workload_state_with_agent(
            fixtures::WORKLOAD_NAMES[0],
            fixtures::AGENT_NAMES[0],
            ExecutionStateSpec::running(),
        );

        let update_workload_state_result = server_tx
            .update_workload_state(vec![wl_state.clone()])
            .await;
        assert!(update_workload_state_result.is_ok());

        tokio::spawn(async move {
            let _ = forward_from_ankaios_to_proto(grpc_tx, &mut server_rx).await;
        });

        // The receiver in the agent receives the message and terminates the infinite waiting-loop.
        drop(server_tx);

        let result = grpc_rx.recv().await.unwrap();

        let proto_workload_state = wl_state.into();

        assert!(matches!(
            result.to_server_enum,
            Some(ToServerEnum::UpdateWorkloadState(grpc_api::UpdateWorkloadState{workload_states}))
            if workload_states == vec!(proto_workload_state)));
    }

    // [utest->swdd~grpc-agent-connection-forwards-commands-to-server~1]
    #[tokio::test]
    async fn utest_to_server_command_forward_from_proto_to_ankaios_ignores_none() {
        let (server_tx, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);

        // simulate the reception of an update workload state grpc from server message
        let mut mock_grpc_ex_request_streaming =
            MockGRPCToServerStreaming::new(LinkedList::from([]));

        // forwards from proto to ankaios
        let forward_result = forward_from_proto_to_ankaios(
            fixtures::AGENT_NAMES[0].to_string(),
            &mut mock_grpc_ex_request_streaming,
            server_tx,
        )
        .await;
        assert!(forward_result.is_err());
        assert!(matches!(
            forward_result.unwrap_err(),
            GrpcMiddlewareError::ConnectionInterrupted(_)
        ));

        // pick received from server message
        let result = server_rx.recv().await;

        assert_eq!(result, None);
    }

    // [utest->swdd~grpc-agent-connection-forwards-commands-to-server~1]
    #[tokio::test]
    async fn utest_to_server_command_forward_from_proto_to_ankaios_returns_goodbye() {
        let (server_tx, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);

        let mut mock_grpc_ex_request_streaming =
            MockGRPCToServerStreaming::new(LinkedList::from([Some(grpc_api::ToServer {
                to_server_enum: Some(ToServerEnum::Goodbye(grpc_api::Goodbye {})),
            })]));

        let forward_result = forward_from_proto_to_ankaios(
            fixtures::AGENT_NAMES[0].to_string(),
            &mut mock_grpc_ex_request_streaming,
            server_tx,
        )
        .await;
        assert_eq!(forward_result.unwrap(), StreamTermination::Goodbye);

        assert_eq!(
            server_rx.recv().await,
            Some(ToServer::Goodbye(commands::Goodbye {
                connection_name: fixtures::AGENT_NAMES[0].to_string()
            }))
        );
        assert_eq!(server_rx.recv().await, None);
    }

    // [utest->swdd~grpc-agent-connection-forwards-commands-to-server~1]
    #[tokio::test]
    async fn utest_to_server_command_forward_from_proto_to_ankaios_returns_end_of_stream() {
        let (server_tx, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);

        let mut mock_grpc_ex_request_streaming =
            MockGRPCToServerStreaming::new(LinkedList::from([None]));

        let forward_result = forward_from_proto_to_ankaios(
            fixtures::AGENT_NAMES[0].to_string(),
            &mut mock_grpc_ex_request_streaming,
            server_tx,
        )
        .await;
        assert_eq!(forward_result.unwrap(), StreamTermination::EndOfStream);

        assert_eq!(server_rx.recv().await, None);
    }

    // [utest->swdd~grpc-agent-connection-forwards-commands-to-server~1]
    #[tokio::test]
    async fn utest_to_server_command_forward_from_proto_to_ankaios_handles_missing_to_server() {
        let (server_tx, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);

        // simulate the reception of an update workload state grpc from server message
        let mut mock_grpc_ex_request_streaming =
            MockGRPCToServerStreaming::new(LinkedList::from([
                Some(grpc_api::ToServer {
                    to_server_enum: None,
                }),
                None,
            ]));

        // forwards from proto to ankaios
        let forward_result = forward_from_proto_to_ankaios(
            fixtures::AGENT_NAMES[0].to_string(),
            &mut mock_grpc_ex_request_streaming,
            server_tx,
        )
        .await;
        assert!(forward_result.is_err());
        assert_eq!(
            forward_result.unwrap_err().to_string(),
            String::from("ReceiveError: 'Missing to_server'")
        );

        // pick received from server message
        let result = server_rx.recv().await;

        assert_eq!(result, None);
    }

    // [utest->swdd~grpc-agent-connection-forwards-commands-to-server~1]
    #[tokio::test]
    async fn utest_to_server_command_forward_from_proto_to_ankaios_fail_on_invalid_state() {
        let (server_tx, mut _server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);
        let workload_named = generate_test_workload_named();
        let agent_name = workload_named.workload.agent.clone();

        let ankaios_update_mask = vec!["bla".into()];

        // simulate the reception of an update workload state grpc from server message
        let mut mock_grpc_ex_request_streaming =
            MockGRPCToServerStreaming::new(LinkedList::from([
                Some(grpc_api::ToServer {
                    to_server_enum: Some(ToServerEnum::Request(Request {
                        request_id: fixtures::REQUEST_ID.to_owned(),
                        request_content: Some(RequestContent::UpdateStateRequest(Box::new(
                            UpdateStateRequest {
                                new_state: None,
                                update_mask: ankaios_update_mask.clone(),
                            },
                        ))),
                    })),
                }),
                None,
            ]));

        // forwards from proto to ankaios
        let forward_result = forward_from_proto_to_ankaios(
            agent_name,
            &mut mock_grpc_ex_request_streaming,
            server_tx,
        )
        .await;
        assert!(forward_result.is_err());
    }

    // [utest->swdd~grpc-agent-connection-forwards-commands-to-server~1]
    #[tokio::test]
    async fn utest_to_server_command_forward_from_proto_to_ankaios_update_workload() {
        let (server_tx, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);
        let workload_named = generate_test_workload_named(); //.name(vars::WORKLOAD_NAMES[0]);
        let agent_name = workload_named.workload.agent.clone();

        let ankaios_state: CompleteState =
            generate_test_complete_state(vec![workload_named]).into();
        let ankaios_update_mask = vec!["bla".into()];

        // simulate the reception of an update workload state grpc from server message
        let mut mock_grpc_ex_request_streaming =
            MockGRPCToServerStreaming::new(LinkedList::from([
                Some(grpc_api::ToServer {
                    to_server_enum: Some(ToServerEnum::Request(Request {
                        request_id: fixtures::REQUEST_ID.to_owned(),
                        request_content: Some(RequestContent::UpdateStateRequest(Box::new(
                            UpdateStateRequest {
                                new_state: Some(ankaios_state.clone()),
                                update_mask: ankaios_update_mask.clone(),
                            },
                        ))),
                    })),
                }),
                None,
            ]));

        // forwards from proto to ankaios
        let forward_result = forward_from_proto_to_ankaios(
            agent_name.clone(),
            &mut mock_grpc_ex_request_streaming,
            server_tx,
        )
        .await;

        assert!(forward_result.is_ok());

        // pick received from server message
        let result = server_rx.recv().await.unwrap();
        let expected_prefixed_my_request_id = format!("{agent_name}@{}", fixtures::REQUEST_ID);

        assert!(matches!(
            result,
            ToServer::Request(Request {
                request_id,
                request_content: Some(RequestContent::UpdateStateRequest(update_request)),
            })
            if request_id == expected_prefixed_my_request_id && update_request.new_state.clone().unwrap() == ankaios_state && update_request.update_mask == ankaios_update_mask));
    }

    // [utest->swdd~grpc-agent-connection-forwards-commands-to-server~1]
    #[tokio::test]
    async fn utest_to_server_command_forward_from_proto_to_ankaios_update_workload_dry_run() {
        let (server_tx, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);
        let workload_named = generate_test_workload_named();
        let agent_name = workload_named.workload.agent.clone();

        let ankaios_state: CompleteState =
            generate_test_complete_state(vec![workload_named]).into();
        let ankaios_update_mask = vec!["bla".into()];

        // simulate the reception of an update workload state grpc from server message
        let mut mock_grpc_ex_request_streaming =
            MockGRPCToServerStreaming::new(LinkedList::from([
                Some(grpc_api::ToServer {
                    to_server_enum: Some(ToServerEnum::Request(Request {
                        request_id: fixtures::REQUEST_ID.to_owned(),
                        request_content: Some(RequestContent::UpdateStateDryRunRequest(Box::new(
                            UpdateStateDryRunRequest {
                                new_state: Some(ankaios_state.clone()),
                                update_mask: ankaios_update_mask.clone(),
                            },
                        ))),
                    })),
                }),
                None,
            ]));

        // forwards from proto to ankaios
        let forward_result = forward_from_proto_to_ankaios(
            agent_name.clone(),
            &mut mock_grpc_ex_request_streaming,
            server_tx,
        )
        .await;

        assert!(forward_result.is_ok());

        // pick received from server message
        let result = server_rx.recv().await.unwrap();
        let expected_prefixed_my_request_id = format!("{agent_name}@{}", fixtures::REQUEST_ID);

        assert!(matches!(
            result,
            ToServer::Request(Request {
                request_id,
                request_content: Some(RequestContent::UpdateStateDryRunRequest(update_request)),
            })
            if request_id == expected_prefixed_my_request_id && update_request.new_state.clone().unwrap() == ankaios_state && update_request.update_mask == ankaios_update_mask));
    }

    // [utest->swdd~grpc-agent-connection-forwards-commands-to-server~1]
    #[tokio::test]
    async fn utest_to_server_command_forward_from_proto_to_ankaios_update_workload_state() {
        let (server_tx, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);

        let proto_wl_state: WorkloadState = generate_test_workload_state_with_agent(
            "fake_workload",
            fixtures::AGENT_NAMES[0],
            ExecutionStateSpec::running(),
        )
        .into();

        // simulate the reception of an update workload state grpc from server message
        let mut mock_grpc_ex_request_streaming =
            MockGRPCToServerStreaming::new(LinkedList::from([
                Some(grpc_api::ToServer {
                    to_server_enum: Some(ToServerEnum::UpdateWorkloadState(
                        grpc_api::UpdateWorkloadState {
                            workload_states: vec![proto_wl_state.clone()],
                        },
                    )),
                }),
                None,
            ]));

        // forwards from proto to ankaios
        let forward_result = forward_from_proto_to_ankaios(
            fixtures::AGENT_NAMES[0].to_string(),
            &mut mock_grpc_ex_request_streaming,
            server_tx,
        )
        .await;

        assert!(forward_result.is_ok());

        // pick received from server message
        let result = server_rx.recv().await.unwrap();

        assert!(matches!(
            result,
            // TODO do a proper check here ...
            ToServer::UpdateWorkloadState(common::commands::UpdateWorkloadState{workload_states})
            if workload_states == vec!(proto_wl_state.try_into().unwrap())
        ));
    }

    #[tokio::test]
    async fn utest_to_server_command_forward_from_proto_to_ankaios_request_complete_state() {
        let (server_tx, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);

        // simulate the reception of an update workload state grpc from server message
        let mut mock_grpc_ex_request_streaming =
            MockGRPCToServerStreaming::new(LinkedList::from([
                Some(grpc_api::ToServer {
                    to_server_enum: Some(ToServerEnum::Request(Request {
                        request_id: fixtures::REQUEST_ID.to_string(),
                        request_content: Some(RequestContent::CompleteStateRequest(
                            CompleteStateRequest {
                                field_mask: vec![],
                                subscribe_for_events: false,
                            },
                        )),
                    })),
                }),
                None,
            ]));

        // forwards from proto to ankaios
        let forward_result = forward_from_proto_to_ankaios(
            fixtures::AGENT_NAMES[0].to_string(),
            &mut mock_grpc_ex_request_streaming,
            server_tx,
        )
        .await;
        assert!(forward_result.is_ok());

        // pick received from server message
        let result = server_rx.recv().await.unwrap();
        // [utest->swdd~agent-adds-workload-prefix-id-control-interface-request~1]
        let expected_prefixed_my_request_id =
            format!("{}@{}", fixtures::AGENT_NAMES[0], fixtures::REQUEST_ID);
        let expected_empty_field_mask: Vec<String> = vec![];
        assert!(matches!(result, ToServer::Request(Request {
                request_id,
                request_content:
                    Some(RequestContent::CompleteStateRequest(
                        CompleteStateRequest { field_mask, subscribe_for_events },
                    )),
            }) if request_id == expected_prefixed_my_request_id && field_mask == expected_empty_field_mask && !subscribe_for_events));
    }

    #[tokio::test]
    async fn utest_to_server_command_forward_from_ankaios_to_proto_request_complete_state() {
        let (server_tx, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);
        let (grpc_tx, mut grpc_rx) = mpsc::channel::<grpc_api::ToServer>(common::CHANNEL_CAPACITY);

        let request_complete_state = CompleteStateRequest {
            field_mask: vec![],
            subscribe_for_events: false,
        };

        let request_complete_state_result = server_tx
            .request_complete_state(
                fixtures::REQUEST_ID.to_owned(),
                request_complete_state.clone(),
            )
            .await;
        assert!(request_complete_state_result.is_ok());

        tokio::spawn(async move {
            let _ = forward_from_ankaios_to_proto(grpc_tx, &mut server_rx).await;
        });

        // The receiver in the agent receives the message and terminates the infinite waiting-loop.
        drop(server_tx);

        let result = grpc_rx.recv().await.unwrap();

        assert!(matches!(
        result.to_server_enum,
        Some(ToServerEnum::Request(Request {
            request_id,
            request_content:
                Some(RequestContent::CompleteStateRequest(
                    CompleteStateRequest { field_mask, subscribe_for_events },
                )),
        }))
        if request_id == fixtures::REQUEST_ID && field_mask == vec![] as Vec<String> && !subscribe_for_events));
    }

    #[tokio::test]
    async fn utest_to_server_command_forward_from_proto_to_ankaios_request_logs() {
        let (server_tx, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);

        let mut mock_grpc_ex_request_streaming =
            MockGRPCToServerStreaming::new(LinkedList::from([
                Some(grpc_api::ToServer {
                    to_server_enum: Some(ToServerEnum::Request(Request {
                        request_id: fixtures::REQUEST_ID.to_owned(),
                        request_content: Some(RequestContent::LogsRequest(LogsRequest {
                            workload_names: vec![
                                WorkloadInstanceName {
                                    workload_name: fixtures::WORKLOAD_NAMES[0].to_string(),
                                    agent_name: fixtures::AGENT_NAMES[0].to_string(),
                                    id: fixtures::WORKLOAD_IDS[0].to_string(),
                                },
                                WorkloadInstanceName {
                                    workload_name: fixtures::WORKLOAD_NAMES[1].to_string(),
                                    agent_name: fixtures::AGENT_NAMES[0].to_string(),
                                    id: fixtures::WORKLOAD_IDS[1].to_string(),
                                },
                            ],
                            follow: Some(true),
                            tail: Some(10),
                            since: Some("since".into()),
                            until: None,
                        })),
                    })),
                }),
                None,
            ]));

        // forwards from proto to ankaios
        let forward_result = forward_from_proto_to_ankaios(
            fixtures::AGENT_NAMES[0].to_string(),
            &mut mock_grpc_ex_request_streaming,
            server_tx,
        )
        .await;
        assert!(forward_result.is_ok());

        // pick received from server message
        let result = server_rx.recv().await.unwrap();
        // [utest->swdd~agent-adds-workload-prefix-id-control-interface-request~1]
        let expected_prefixed_my_request_id =
            format!("{}@{}", fixtures::AGENT_NAMES[0], fixtures::REQUEST_ID);
        let expected_workload_names: Vec<WorkloadInstanceName> = vec![
            WorkloadInstanceName {
                workload_name: fixtures::WORKLOAD_NAMES[0].to_string(),
                agent_name: fixtures::AGENT_NAMES[0].to_string(),
                id: fixtures::WORKLOAD_IDS[0].to_string(),
            },
            WorkloadInstanceName {
                workload_name: fixtures::WORKLOAD_NAMES[1].to_string(),
                agent_name: fixtures::AGENT_NAMES[0].to_string(),
                id: fixtures::WORKLOAD_IDS[1].to_string(),
            },
        ];

        assert!(matches!(result, ToServer::Request(Request {
                request_id,
                request_content:
                    Some(RequestContent::LogsRequest(
                        LogsRequest { workload_names, follow, tail, since, until },
                    )),
            }) if request_id == expected_prefixed_my_request_id
                   && workload_names == expected_workload_names
                   && follow == Some(true) && tail == Some(10)
                   && since == Some("since".into())  && until.is_none()));
    }

    #[tokio::test]
    async fn utest_to_server_command_forward_from_proto_to_ankaios_request_cancel_logs() {
        let (server_tx, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);

        let mut mock_grpc_ex_request_streaming =
            MockGRPCToServerStreaming::new(LinkedList::from([
                Some(grpc_api::ToServer {
                    to_server_enum: Some(ToServerEnum::Request(Request {
                        request_id: fixtures::REQUEST_ID.to_string(),
                        request_content: Some(RequestContent::LogsCancelRequest(
                            LogsCancelRequest {},
                        )),
                    })),
                }),
                None,
            ]));

        // forwards from proto to ankaios
        let forward_result = forward_from_proto_to_ankaios(
            fixtures::AGENT_NAMES[0].to_string(),
            &mut mock_grpc_ex_request_streaming,
            server_tx,
        )
        .await;
        assert!(forward_result.is_ok());

        // pick received from server message
        let result = server_rx.recv().await.unwrap();
        // [utest->swdd~agent-adds-workload-prefix-id-control-interface-request~1]
        let expected_prefixed_my_request_id =
            format!("{}@{}", fixtures::AGENT_NAMES[0], fixtures::REQUEST_ID);

        assert!(matches!(
            result,
            ToServer::Request(Request {
                request_id,
                request_content: Some(RequestContent::LogsCancelRequest(
                    LogsCancelRequest {},
                )),
            }) if request_id == expected_prefixed_my_request_id
        ));
    }

    #[tokio::test]
    async fn utest_to_server_command_forward_to_ankaios_to_proto_logs() {
        let (server_tx, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);

        let mut mock_grpc_ex_request_streaming =
            MockGRPCToServerStreaming::new(LinkedList::from([
                Some(grpc_api::ToServer {
                    to_server_enum: Some(ToServerEnum::LogEntriesResponse(
                        crate::LogEntriesResponse {
                            request_id: fixtures::REQUEST_ID.into(),
                            log_entries_response: Some(LogEntriesResponse {
                                log_entries: vec![
                                    LogEntry {
                                        workload_name: Some(WorkloadInstanceName {
                                            workload_name: fixtures::WORKLOAD_NAMES[0].to_string(),
                                            agent_name: fixtures::AGENT_NAMES[1].to_string(),
                                            id: fixtures::WORKLOAD_IDS[0].to_string(),
                                        }),
                                        message: LOG_MESSAGE_1.to_string(),
                                    },
                                    LogEntry {
                                        workload_name: Some(WorkloadInstanceName {
                                            workload_name: fixtures::WORKLOAD_NAMES[1].to_string(),
                                            agent_name: fixtures::AGENT_NAMES[1].to_string(),
                                            id: fixtures::WORKLOAD_IDS[1].to_string(),
                                        }),
                                        message: LOG_MESSAGE_2.to_string(),
                                    },
                                ],
                            }),
                        },
                    )),
                }),
                None,
            ]));

        // forwards from proto to ankaios
        let forward_result = forward_from_proto_to_ankaios(
            fixtures::AGENT_NAMES[0].to_string(),
            &mut mock_grpc_ex_request_streaming,
            server_tx,
        )
        .await;
        assert!(forward_result.is_ok());

        // pick received from server message
        let result = server_rx.recv().await.unwrap();

        assert!(matches!(
            result,
            ToServer::LogEntriesResponse(
                request_id,
                LogEntriesResponse { log_entries }
            ) if request_id == fixtures::REQUEST_ID
                 && matches!(log_entries.as_slice(),
                            [LogEntry{ workload_name: Some(WorkloadInstanceName{ workload_name: workload_name_1, agent_name: agent_name_1, id: id_1 }), message: message_1 },
                             LogEntry{ workload_name: Some(WorkloadInstanceName{ workload_name: workload_name_2, agent_name: agent_name_2, id: id_2 }), message: message_2 }]
                            if workload_name_1 == fixtures::WORKLOAD_NAMES[0] && agent_name_1 == fixtures::AGENT_NAMES[1] && id_1 == fixtures::WORKLOAD_IDS[0] && message_1 == LOG_MESSAGE_1
                               && workload_name_2 == fixtures::WORKLOAD_NAMES[1] && agent_name_2 == fixtures::AGENT_NAMES[1] && id_2 == fixtures::WORKLOAD_IDS[1] && message_2 == LOG_MESSAGE_2)
        ));
    }

    #[tokio::test]
    async fn utest_to_server_command_forward_to_ankaios_to_proto_empty_logs() {
        let (server_tx, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);

        let mut mock_grpc_ex_request_streaming =
            MockGRPCToServerStreaming::new(LinkedList::from([
                Some(grpc_api::ToServer {
                    to_server_enum: Some(ToServerEnum::LogEntriesResponse(
                        crate::LogEntriesResponse {
                            request_id: fixtures::REQUEST_ID.into(),
                            log_entries_response: None,
                        },
                    )),
                }),
                None,
            ]));

        // forwards from proto to ankaios
        let forward_result = forward_from_proto_to_ankaios(
            fixtures::AGENT_NAMES[0].to_string(),
            &mut mock_grpc_ex_request_streaming,
            server_tx,
        )
        .await;
        assert!(forward_result.is_ok());

        // pick received from server message
        let result = server_rx.recv().await;
        // [utest->swdd~agent-adds-workload-prefix-id-control-interface-request~1]

        assert!(result.is_none());
    }

    #[tokio::test]
    async fn utest_to_server_command_forward_from_ankaios_to_proto_logs() {
        let (server_tx, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);
        let (grpc_tx, mut grpc_rx) = mpsc::channel::<grpc_api::ToServer>(common::CHANNEL_CAPACITY);

        let forward_logs_result = server_tx
            .log_entries_response(
                fixtures::REQUEST_ID.to_owned(),
                LogEntriesResponse {
                    log_entries: vec![
                        LogEntry {
                            workload_name: Some(WorkloadInstanceName {
                                workload_name: fixtures::WORKLOAD_NAMES[0].to_string(),
                                agent_name: fixtures::AGENT_NAMES[1].to_string(),
                                id: fixtures::WORKLOAD_IDS[0].to_string(),
                            }),
                            message: LOG_MESSAGE_1.to_string(),
                        },
                        LogEntry {
                            workload_name: Some(WorkloadInstanceName {
                                workload_name: fixtures::WORKLOAD_NAMES[1].to_string(),
                                agent_name: fixtures::AGENT_NAMES[1].to_string(),
                                id: fixtures::WORKLOAD_IDS[1].to_string(),
                            }),
                            message: LOG_MESSAGE_2.to_string(),
                        },
                    ],
                },
            )
            .await;

        assert!(forward_logs_result.is_ok());

        tokio::spawn(async move {
            let _ = forward_from_ankaios_to_proto(grpc_tx, &mut server_rx).await;
        });

        // The receiver in the agent receives the message and terminates the infinite waiting-loop.
        drop(server_tx);

        let result = grpc_rx.recv().await.unwrap();

        assert!(matches!(
            result.to_server_enum,
            Some(ToServerEnum::LogEntriesResponse(grpc_api::LogEntriesResponse {
                request_id,
                log_entries_response: Some(LogEntriesResponse { log_entries })
            })) if request_id == fixtures::REQUEST_ID
                    && matches!(log_entries.as_slice(),
                                [LogEntry{ workload_name: Some(WorkloadInstanceName{ workload_name: workload_name_1, agent_name: agent_name_1, id: id_1 }), message: message_1 },
                                 LogEntry{ workload_name: Some(WorkloadInstanceName{ workload_name: workload_name_2, agent_name: agent_name_2, id: id_2 }), message: message_2 }]
                                if workload_name_1 == fixtures::WORKLOAD_NAMES[0] && agent_name_1 == fixtures::AGENT_NAMES[1] && id_1 == fixtures::WORKLOAD_IDS[0] && message_1 == LOG_MESSAGE_1
                                   && workload_name_2 == fixtures::WORKLOAD_NAMES[1] && agent_name_2 == fixtures::AGENT_NAMES[1] && id_2 == fixtures::WORKLOAD_IDS[1] && message_2 == LOG_MESSAGE_2)
        ));
    }

    // [utest->swdd~grpc-agent-connection-forwards-commands-to-server~1]
    #[tokio::test]
    async fn utest_to_server_command_forward_from_proto_to_ankaios_logs_stop_response() {
        let (server_tx, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);

        let request_id = fixtures::REQUEST_ID.to_string();
        let workload_instance_name = WorkloadInstanceName {
            workload_name: fixtures::WORKLOAD_NAMES[0].to_string(),
            agent_name: fixtures::AGENT_NAMES[0].to_string(),
            id: fixtures::WORKLOAD_IDS[0].to_string(),
        };

        let mut mock_grpc_ex_request_streaming =
            MockGRPCToServerStreaming::new(LinkedList::from([
                Some(grpc_api::ToServer {
                    to_server_enum: Some(ToServerEnum::LogsStopResponse(crate::LogsStopResponse {
                        request_id: request_id.clone(),
                        logs_stop_response: Some(LogsStopResponse {
                            workload_name: Some(workload_instance_name.clone()),
                        }),
                    })),
                }),
                None,
            ]));

        let forward_result = forward_from_proto_to_ankaios(
            fixtures::AGENT_NAMES[0].to_string(),
            &mut mock_grpc_ex_request_streaming,
            server_tx,
        )
        .await;
        assert!(forward_result.is_ok());

        // pick received from server message
        let result = server_rx.recv().await.unwrap();

        assert!(matches!(
            result,
            ToServer::LogsStopResponse(
                received_request_id,
                LogsStopResponse {
                    workload_name: received_workload_instance_name
                }
            ) if received_request_id == request_id && received_workload_instance_name == Some(workload_instance_name)
        ));
    }

    // [utest->swdd~grpc-agent-connection-forwards-commands-to-server~1]
    #[tokio::test]
    async fn utest_to_server_command_forward_from_proto_to_ankaios_empty_logs_stop_response() {
        let (server_tx, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);

        let mut mock_grpc_ex_request_streaming =
            MockGRPCToServerStreaming::new(LinkedList::from([
                Some(grpc_api::ToServer {
                    to_server_enum: Some(ToServerEnum::LogsStopResponse(crate::LogsStopResponse {
                        request_id: fixtures::REQUEST_ID.into(),
                        logs_stop_response: None,
                    })),
                }),
                None,
            ]));

        // forwards from proto to ankaios
        let forward_result = forward_from_proto_to_ankaios(
            fixtures::AGENT_NAMES[0].to_string(),
            &mut mock_grpc_ex_request_streaming,
            server_tx,
        )
        .await;
        assert!(forward_result.is_ok());

        // pick received from server message
        let result = server_rx.recv().await;

        assert!(result.is_none());
    }

    // [utest->swdd~grpc-client-forwards-commands-to-grpc-agent-connection~1]
    #[tokio::test]
    async fn utest_to_server_command_forward_from_ankaios_to_proto_logs_stop_response() {
        let (server_tx, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);
        let (grpc_tx, mut grpc_rx) = mpsc::channel::<grpc_api::ToServer>(common::CHANNEL_CAPACITY);

        let request_id = fixtures::REQUEST_ID.to_string();
        let workload_instance_name = WorkloadInstanceName {
            workload_name: fixtures::WORKLOAD_NAMES[0].to_string(),
            agent_name: fixtures::AGENT_NAMES[0].to_string(),
            id: fixtures::WORKLOAD_IDS[0].to_string(),
        };

        let forward_logs_result = server_tx
            .logs_stop_response(
                request_id.clone(),
                LogsStopResponse {
                    workload_name: Some(workload_instance_name.clone()),
                },
            )
            .await;

        assert!(forward_logs_result.is_ok());

        tokio::spawn(async move {
            let _ = forward_from_ankaios_to_proto(grpc_tx, &mut server_rx).await;
        });

        // The receiver in the agent receives the message and terminates the infinite waiting-loop.
        drop(server_tx);

        let result = grpc_rx.recv().await.unwrap();

        assert_eq!(
            result.to_server_enum,
            Some(ToServerEnum::LogsStopResponse(grpc_api::LogsStopResponse {
                request_id: request_id.clone(),
                logs_stop_response: Some(LogsStopResponse {
                    workload_name: Some(workload_instance_name)
                })
            }))
        );
    }

    // [utest->swdd~grpc-agent-connection-forwards-commands-to-server~1]
    #[tokio::test]
    async fn utest_to_server_command_forward_from_proto_to_ankaios_ignore_unexpected_messages() {
        let (server_tx, mut server_rx) = mpsc::channel::<ToServer>(common::CHANNEL_CAPACITY);

        let mut mock_grpc_ex_request_streaming =
            MockGRPCToServerStreaming::new(LinkedList::from([
                Some(grpc_api::ToServer {
                    to_server_enum: Some(ToServerEnum::AgentHello(crate::AgentHello {
                        agent_name: fixtures::AGENT_NAMES[0].to_string(),
                        protocol_version: common::ANKAIOS_VERSION.into(),
                        tags: None,
                    })),
                }),
                Some(grpc_api::ToServer {
                    to_server_enum: Some(ToServerEnum::CommanderHello(crate::CommanderHello {
                        protocol_version: common::ANKAIOS_VERSION.into(),
                    })),
                }),
                None,
            ]));

        // forwards from proto to ankaios
        let forward_result = forward_from_proto_to_ankaios(
            fixtures::AGENT_NAMES[0].to_string(),
            &mut mock_grpc_ex_request_streaming,
            server_tx,
        )
        .await;
        assert!(forward_result.is_ok());

        // assert ignored AgentHello
        let result = server_rx.recv().await;
        assert!(result.is_none());

        // assert ignored CommanderHello
        let result = server_rx.recv().await;
        assert!(result.is_none());
    }
}
