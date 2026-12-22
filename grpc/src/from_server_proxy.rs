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
use crate::client_senders_map::{ClientSender, ClientSendersMap};
use crate::grpc_api::{self, from_server::FromServerEnum};
use crate::grpc_middleware_error::GrpcMiddlewareError;

use ankaios_api::ank_base::{
    DeletedWorkload, LogsRequest, Response, ResponseContent, WorkloadInstanceName, WorkloadNamed,
    WorkloadState, WorkloadStateSpec,
};
use common::from_server_interface::{
    FromServer, FromServerInterface, FromServerReceiver, FromServerSender,
};
use common::request_id_prepending::detach_prefix_from_request_id;

use async_trait::async_trait;
use std::collections::HashMap;
use std::mem::take;
use tonic::Streaming;

pub struct GRPCFromServerStreaming {
    inner: Streaming<grpc_api::FromServer>,
}

impl GRPCFromServerStreaming {
    pub fn new(inner: Streaming<grpc_api::FromServer>) -> Self {
        Self { inner }
    }
}

#[async_trait]
impl GRPCStreaming<grpc_api::FromServer> for GRPCFromServerStreaming {
    async fn message(&mut self) -> Result<Option<grpc_api::FromServer>, tonic::Status> {
        self.inner.message().await
    }
}

// [impl->swdd~grpc-client-forwards-from-server-messages-to-agent~1]
pub async fn forward_from_proto_to_ankaios(
    grpc_streaming: &mut impl GRPCStreaming<grpc_api::FromServer>,
    agent_tx: &FromServerSender,
) -> Result<(), GrpcMiddlewareError> {
    while let Some(value) = grpc_streaming.message().await? {
        log::trace!("RESPONSE={value:?}");

        let try_block = async {
            match value
                .from_server_enum
                .ok_or(GrpcMiddlewareError::ReceiveError(
                    "Missing AgentReply.".to_string(),
                ))? {
                FromServerEnum::ServerHello(obj) => {
                    agent_tx
                        .server_hello(
                            None,
                            obj.added_workloads
                                .into_iter()
                                .map(|added_workload| added_workload.try_into())
                                .collect::<Result<Vec<WorkloadNamed>, _>>()
                                .map_err(GrpcMiddlewareError::ConversionError)?,
                        )
                        .await?;
                }
                FromServerEnum::UpdateWorkload(obj) => {
                    agent_tx
                        .update_workload(
                            obj.added_workloads
                                .into_iter()
                                .map(|added_workload| added_workload.try_into())
                                .collect::<Result<Vec<WorkloadNamed>, _>>()
                                .map_err(GrpcMiddlewareError::ConversionError)?,
                            obj.deleted_workloads
                                .into_iter()
                                .map(|deleted_workload| deleted_workload.try_into())
                                .collect::<Result<Vec<DeletedWorkload>, _>>()
                                .map_err(GrpcMiddlewareError::ConversionError)?,
                        )
                        .await?;
                }
                FromServerEnum::UpdateWorkloadState(obj) => {
                    agent_tx
                        .update_workload_state(
                            obj.workload_states
                                .into_iter()
                                .map(|x| x.try_into())
                                .collect::<Result<Vec<_>, _>>()
                                .map_err(GrpcMiddlewareError::ConversionError)?,
                        )
                        .await?;
                }
                FromServerEnum::Response(response) => {
                    // [impl->swdd~agent-adds-workload-prefix-id-control-interface-request~1]
                    agent_tx.response(response).await?;
                }
                FromServerEnum::LogsRequest(grpc_api::LogsRequest {
                    request_id,
                    logs_request,
                }) => {
                    let Some(logs_request) = logs_request else {
                        log::warn!("LogRequest '{request_id}' did not return actual request");
                        return Ok(());
                    };
                    agent_tx.logs_request(request_id, logs_request).await?;
                }
                FromServerEnum::LogsCancelRequest(grpc_api::LogsCancelRequest { request_id }) => {
                    agent_tx.logs_cancel_request(request_id).await?;
                }
            }
            Ok(()) as Result<(), GrpcMiddlewareError>
        }
        .await;

        if let Err::<(), GrpcMiddlewareError>(error) = try_block {
            log::debug!("Could not forward from server message: {error}");
        }
    }

    Ok(())
}

// [impl->swdd~grpc-server-logs-undelivered-client-messages~1]
async fn send_to_client(sender: &ClientSender, receiver_name: &str, message: FromServerEnum) {
    if let Err(error) = sender
        .send(Ok(grpc_api::FromServer {
            from_server_enum: Some(message),
        }))
        .await
    {
        let summary = error
            .0
            .as_ref()
            .ok()
            .and_then(|message| message.from_server_enum.as_ref())
            .map_or_else(|| "gRPC message".to_owned(), undelivered_message_summary);
        log::warn!("Could not send {summary} to '{receiver_name}': {error}");
    }
}

fn undelivered_message_summary(message: &FromServerEnum) -> String {
    fn workload_names<'a>(
        instances: impl Iterator<Item = Option<&'a WorkloadInstanceName>>,
    ) -> Vec<&'a str> {
        instances
            .flatten()
            .map(|instance| instance.workload_name.as_str())
            .collect()
    }

    match message {
        FromServerEnum::ServerHello(hello) => format!(
            "ServerHello (added: {:?})",
            workload_names(
                hello
                    .added_workloads
                    .iter()
                    .map(|w| w.instance_name.as_ref())
            )
        ),
        FromServerEnum::UpdateWorkload(update) => format!(
            "UpdateWorkload (added: {:?}, deleted: {:?})",
            workload_names(
                update
                    .added_workloads
                    .iter()
                    .map(|w| w.instance_name.as_ref())
            ),
            workload_names(
                update
                    .deleted_workloads
                    .iter()
                    .map(|w| w.instance_name.as_ref())
            )
        ),
        FromServerEnum::UpdateWorkloadState(update) => format!(
            "UpdateWorkloadState (workloads: {:?})",
            workload_names(
                update
                    .workload_states
                    .iter()
                    .map(|w| w.instance_name.as_ref())
            )
        ),
        FromServerEnum::Response(response) => {
            format!("Response for request {:?}", response.request_id)
        }
        FromServerEnum::LogsRequest(request) => format!("LogsRequest {:?}", request.request_id),
        FromServerEnum::LogsCancelRequest(request) => {
            format!("LogsCancelRequest {:?}", request.request_id)
        }
    }
}

// [impl->swdd~grpc-server-forwards-from-server-messages-to-grpc-client~1]
pub async fn forward_from_ankaios_to_proto(
    agent_senders: &ClientSendersMap,
    commander_senders: &ClientSendersMap,
    receiver: &mut FromServerReceiver,
) {
    while let Some(from_server_msg) = receiver.recv().await {
        match from_server_msg {
            FromServer::ServerHello(method_obj) => {
                log::trace!("Received ServerHello from server: {method_obj:?}.");

                let agent_name = method_obj.agent_name.unwrap_or(String::default());

                if let Some(sender) = agent_senders.get(&agent_name) {
                    send_to_client(
                        &sender,
                        &agent_name,
                        FromServerEnum::ServerHello(grpc_api::ServerHello {
                            added_workloads: method_obj
                                .added_workloads
                                .into_iter()
                                .map(|x| x.into())
                                .collect(),
                        }),
                    )
                    .await;
                } else {
                    log::warn!("Unknown agent with name: '{agent_name}'");
                }
            }
            FromServer::UpdateWorkload(method_obj) => {
                log::trace!("Received UpdateWorkload from server: {method_obj:?}.");

                distribute_workloads_to_agents(
                    agent_senders,
                    method_obj.added_workloads,
                    method_obj.deleted_workloads,
                )
                .await;
            }
            FromServer::UpdateWorkloadState(method_obj) => {
                log::trace!("Received UpdateWorkloadState from server: {method_obj:?}");

                distribute_workload_states_to_agents(agent_senders, method_obj.workload_states)
                    .await;
            }
            FromServer::Response(response) => {
                let (receiver_name, request_id) =
                    detach_prefix_from_request_id(response.request_id.as_ref());
                // [impl->swdd~grpc-server-forwards-responses-to-commander~1]
                // The response may target either an agent or a commander application
                // (e.g. the Ankaios CLI). Both are stored in separate senders maps.
                if let Some(sender) = agent_senders
                    .get(&receiver_name)
                    .or_else(|| commander_senders.get(&receiver_name))
                {
                    let response_content: Option<ResponseContent> = response.response_content;
                    log::trace!("Sending response to '{receiver_name}': {response_content:?}.");

                    send_to_client(
                        &sender,
                        &receiver_name,
                        FromServerEnum::Response(Response {
                            request_id,
                            response_content,
                        }),
                    )
                    .await;
                } else {
                    log::warn!("Unknown response receiver with name: '{receiver_name}'");
                }
            }
            FromServer::LogsRequest(request_id, logs_request) => {
                log::trace!("Received LogsRequest from server: {logs_request:?}");
                distribute_log_requests_to_agent(agent_senders, request_id, logs_request).await;
            }
            FromServer::LogsCancelRequest(request_id) => {
                log::trace!("Received LogsCancelRequest from server");
                distribute_log_cancel_requests_to_agent(agent_senders, request_id).await;
            }
            FromServer::ServerGone => {
                log::warn!(
                    "Received ServerGone message is ignored. ServerGone is not expected to be sent over the network."
                )
            }
            FromServer::Stop(_method_obj) => {
                log::debug!("Received Stop from server.");
                // TODO: handle the call
                break;
            }
        }
    }
}

// [impl->swdd~grpc-server-forwards-from-server-messages-to-grpc-client~1]
async fn distribute_workload_states_to_agents(
    agent_senders: &ClientSendersMap,
    workload_state_collection: Vec<WorkloadStateSpec>,
) {
    // Workload states are agent related. Sending a flattened set here is not very good for the performance ...

    for agent_name in agent_senders.get_all_client_names() {
        // Filter the workload states as we don't want to send an agent its own updates
        let filtered_workload_states: Vec<WorkloadState> = workload_state_collection
            .clone()
            .into_iter()
            .filter(|workload_state| workload_state.instance_name.agent_name() != agent_name)
            .map(|x| x.into())
            .collect();
        if filtered_workload_states.is_empty() {
            log::trace!(
                "Skipping sending workload states to agent '{agent_name}'. Nothing to send."
            );
            continue;
        }

        if let Some(sender) = agent_senders.get(&agent_name) {
            log::trace!(
                "Sending workload states to agent '{agent_name}': {filtered_workload_states:?}."
            );
            send_to_client(
                &sender,
                &agent_name,
                FromServerEnum::UpdateWorkloadState(grpc_api::UpdateWorkloadState {
                    workload_states: filtered_workload_states,
                }),
            )
            .await;
        } else {
            log::info!(
                "Skipping sending workload states to agent '{agent_name}'. Agent disappeared in the meantime."
            );
        }
    }
}

#[derive(Debug, Default)]
struct UpdatedWorkloads {
    added_workloads: Vec<WorkloadNamed>,
    deleted_workloads: Vec<DeletedWorkload>,
}

type AgentWorkloadMap = HashMap<String, UpdatedWorkloads>;

fn get_workloads_per_agent(
    added_workloads: Vec<WorkloadNamed>,
    deleted_workloads: Vec<DeletedWorkload>,
) -> AgentWorkloadMap {
    let mut agent_workloads: AgentWorkloadMap = HashMap::new();

    added_workloads.into_iter().for_each(|added_workload| {
        agent_workloads
            .entry(added_workload.instance_name.agent_name.to_owned())
            .or_default()
            .added_workloads
            .push(added_workload);
    });

    deleted_workloads.into_iter().for_each(|deleted_workload| {
        agent_workloads
            .entry(deleted_workload.instance_name.agent_name().to_owned())
            .or_default()
            .deleted_workloads
            .push(deleted_workload);
    });

    agent_workloads
}

// [impl->swdd~grpc-server-forwards-from-server-messages-to-grpc-client~1]
async fn distribute_workloads_to_agents(
    agent_senders: &ClientSendersMap,
    added_workloads: Vec<WorkloadNamed>,
    deleted_workloads: Vec<DeletedWorkload>,
) {
    // [impl->swdd~grpc-server-sorts-commands-according-agents~1]
    for (
        agent_name,
        UpdatedWorkloads {
            added_workloads,
            deleted_workloads,
        },
    ) in get_workloads_per_agent(added_workloads, deleted_workloads)
    {
        if let Some(sender) = agent_senders.get(&agent_name) {
            log::trace!(
                "Sending added and deleted workloads to agent '{agent_name}'.\n\tAdded workloads: {added_workloads:?}.\n\tDeleted workloads: {deleted_workloads:?}."
            );
            send_to_client(
                &sender,
                &agent_name,
                FromServerEnum::UpdateWorkload(grpc_api::UpdateWorkload {
                    added_workloads: added_workloads.into_iter().map(|x| x.into()).collect(),
                    deleted_workloads: deleted_workloads.into_iter().map(|x| x.into()).collect(),
                }),
            )
            .await;
        } else {
            log::info!(
                "Agent {agent_name} not found, workloads not sent. Waiting for agent to connect."
            )
        }
    }
}

async fn distribute_log_requests_to_agent(
    agent_senders: &ClientSendersMap,
    request_id: String,
    mut logs_request: LogsRequest,
) {
    for (agent, workloads) in
        group_workload_instance_names_by_agent(take(&mut logs_request.workload_names))
    {
        let logs_requests_for_agent = LogsRequest {
            workload_names: workloads,
            ..logs_request.clone()
        };
        if let Some(sender) = agent_senders.get(&agent) {
            log::trace!("Sending logs request '{logs_requests_for_agent:?}' to agent '{agent}'");
            send_to_client(
                &sender,
                &agent,
                FromServerEnum::LogsRequest(grpc_api::LogsRequest {
                    request_id: request_id.clone(),
                    logs_request: Some(logs_requests_for_agent),
                }),
            )
            .await;
        }
    }
}

async fn distribute_log_cancel_requests_to_agent(
    agent_senders: &ClientSendersMap,
    request_id: String,
) {
    for agent in agent_senders.get_all_client_names() {
        if let Some(sender) = agent_senders.get(&agent) {
            log::trace!(
                "Sending logs cancel request with id '{}' to agent '{}'",
                request_id.clone(),
                agent
            );
            send_to_client(
                &sender,
                &agent,
                FromServerEnum::LogsCancelRequest(grpc_api::LogsCancelRequest {
                    request_id: request_id.clone(),
                }),
            )
            .await;
        } else {
            log::debug!("Sender for agent '{agent}' gone while iterating all agents");
            continue;
        }
    }
}

fn group_workload_instance_names_by_agent(
    workloads: Vec<WorkloadInstanceName>,
) -> HashMap<String, Vec<WorkloadInstanceName>> {
    let mut res: HashMap<String, Vec<WorkloadInstanceName>> = HashMap::new();
    for w in workloads {
        res.entry(w.agent_name.to_owned()).or_default().push(w);
    }
    res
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
    extern crate serde;
    extern crate tonic;
    use super::{
        forward_from_ankaios_to_proto, forward_from_proto_to_ankaios, undelivered_message_summary,
    };
    use crate::grpc_api::{self, FromServer, UpdateWorkload, from_server::FromServerEnum};
    use crate::{client_senders_map::ClientSendersMap, from_server_proxy::GRPCStreaming};

    use ankaios_api::ank_base::{
        self, CompleteState, CompleteStateResponse, Dependencies, ExecutionStateSpec, LogsRequest,
        Response, ResponseContent, State, Workload, WorkloadInstanceName, WorkloadMap,
    };
    use ankaios_api::test_utils::{
        fixtures, generate_test_deleted_workload_with_params, generate_test_workload,
        generate_test_workload_named_with_params, generate_test_workload_state_with_agent,
        generate_test_workload_with_params,
    };
    use common::from_server_interface::{self, FromServerInterface};

    use async_trait::async_trait;
    use std::collections::{HashMap, LinkedList};
    use tokio::sync::mpsc::error::TryRecvError;
    use tokio::{
        join,
        sync::mpsc::{self, Receiver, Sender},
    };

    type TestSetup = (
        Sender<from_server_interface::FromServer>,
        Receiver<from_server_interface::FromServer>,
        Sender<Result<FromServer, tonic::Status>>,
        Receiver<Result<FromServer, tonic::Status>>,
        ClientSendersMap,
    );

    // [utest->swdd~grpc-server-logs-undelivered-client-messages~1]
    #[test]
    fn utest_undelivered_workload_update_lists_affected_workloads_without_configuration() {
        let update = FromServerEnum::UpdateWorkload(UpdateWorkload {
            added_workloads: vec![grpc_api::AddedWorkload {
                instance_name: Some(WorkloadInstanceName {
                    workload_name: "added_workload".to_owned(),
                    ..Default::default()
                }),
                workload: Some(Workload {
                    runtime_config: Some("example configuration".to_owned()),
                    ..Default::default()
                }),
            }],
            deleted_workloads: vec![grpc_api::DeletedWorkload {
                instance_name: Some(WorkloadInstanceName {
                    workload_name: "deleted_workload".to_owned(),
                    ..Default::default()
                }),
                ..Default::default()
            }],
        });

        assert_eq!(
            undelivered_message_summary(&update),
            "UpdateWorkload (added: [\"added_workload\"], deleted: [\"deleted_workload\"])"
        );
    }

    // [utest->swdd~grpc-server-logs-undelivered-client-messages~1]
    #[test]
    fn utest_undelivered_response_identifies_request_without_response_content() {
        let response = FromServerEnum::Response(Response {
            request_id: "request-42".to_owned(),
            response_content: Some(ResponseContent::LogEntriesResponse(
                ank_base::LogEntriesResponse {
                    log_entries: vec![ank_base::LogEntry {
                        message: "example workload log line".to_owned(),
                        ..Default::default()
                    }],
                },
            )),
        });

        assert_eq!(
            undelivered_message_summary(&response),
            "Response for request \"request-42\""
        );
    }

    fn create_test_setup(agent_name: &str) -> TestSetup {
        let (to_manager, manager_receiver) =
            mpsc::channel::<from_server_interface::FromServer>(common::CHANNEL_CAPACITY);
        let (agent_tx, agent_rx) =
            mpsc::channel::<Result<FromServer, tonic::Status>>(common::CHANNEL_CAPACITY);

        let agent_senders_map = ClientSendersMap::new();

        agent_senders_map.insert(agent_name, agent_tx.clone());

        (
            to_manager,
            manager_receiver,
            agent_tx,
            agent_rx,
            agent_senders_map,
        )
    }

    #[derive(Default, Clone)]
    struct MockGRPCFromServerStreaming {
        msgs: LinkedList<Option<grpc_api::FromServer>>,
    }
    impl MockGRPCFromServerStreaming {
        fn new(msgs: LinkedList<Option<grpc_api::FromServer>>) -> Self {
            MockGRPCFromServerStreaming { msgs }
        }
    }
    #[async_trait]
    impl GRPCStreaming<grpc_api::FromServer> for MockGRPCFromServerStreaming {
        async fn message(&mut self) -> Result<Option<grpc_api::FromServer>, tonic::Status> {
            if let Some(msg) = self.msgs.pop_front() {
                Ok(msg)
            } else {
                Err(tonic::Status::new(tonic::Code::Unknown, "test"))
            }
        }
    }

    #[test]
    fn utest_get_workloads_per_agent_one_agent_one_workload() {
        let added_workloads = vec![
            generate_test_workload_named_with_params("name 1", "agent1", "runtime1"),
            generate_test_workload_named_with_params("name 2", "agent1", "runtime2"),
            generate_test_workload_named_with_params("name 3", "agent2", "runtime3"),
        ];

        let deleted_workloads = vec![
            generate_test_deleted_workload_with_params(
                "agent1".to_string(),
                "workload 8".to_string(),
            ),
            generate_test_deleted_workload_with_params(
                "agent4".to_string(),
                "workload 9".to_string(),
            ),
        ];

        let workload_map = super::get_workloads_per_agent(added_workloads, deleted_workloads);
        assert_eq!(workload_map.len(), 3);

        let agent1_workloads = workload_map.get("agent1").unwrap();
        let agent1_added_workloads = &agent1_workloads.added_workloads;
        let agent1_deleted_workloads = &agent1_workloads.deleted_workloads;
        assert_eq!(agent1_added_workloads.len(), 2);
        assert_eq!(agent1_deleted_workloads.len(), 1);

        let workload1 = &agent1_added_workloads[0];
        let workload2 = &agent1_added_workloads[1];
        assert_eq!(workload1.instance_name.agent_name(), "agent1");
        assert_eq!(workload1.workload.runtime, "runtime1");
        assert_eq!(workload2.instance_name.agent_name(), "agent1");
        assert_eq!(workload2.workload.runtime, "runtime2");

        let deleted_workload1 = &agent1_deleted_workloads[0];
        assert_eq!(deleted_workload1.instance_name.agent_name(), "agent1");
        assert_eq!(
            deleted_workload1.instance_name.workload_name(),
            "workload 8"
        );

        let agent2_workloads = workload_map.get("agent2").unwrap();
        let agent2_added_workloads = &agent2_workloads.added_workloads;
        let agent2_deleted_workloads = &agent2_workloads.deleted_workloads;
        assert_eq!(agent2_added_workloads.len(), 1);
        assert_eq!(agent2_deleted_workloads.len(), 0);

        let workload3 = &agent2_added_workloads[0];
        assert_eq!(workload3.instance_name.agent_name(), "agent2");
        assert_eq!(workload3.workload.runtime, "runtime3");

        assert!(!workload_map.contains_key("agent3"));

        let agent4_workloads = workload_map.get("agent4").unwrap();
        let agent4_added_workloads = &agent4_workloads.added_workloads;
        let agent4_deleted_workloads = &agent4_workloads.deleted_workloads;
        assert_eq!(agent4_added_workloads.len(), 0);
        assert_eq!(agent4_deleted_workloads.len(), 1);

        let workload3 = &agent4_deleted_workloads[0];
        assert_eq!(workload3.instance_name.agent_name(), "agent4");
        assert_eq!(workload3.instance_name.workload_name(), "workload 9");
    }

    #[tokio::test]
    async fn utest_from_server_proxy_forward_from_ankaios_to_proto_update_workload() {
        let agent = "agent_X";
        let (to_manager, mut manager_receiver, _, mut agent_rx, agent_senders_map) =
            create_test_setup(agent);

        // As the channel capacity is big enough the await is satisfied right away
        let update_workload_result = to_manager
            .update_workload(
                vec![generate_test_workload_named_with_params(
                    "name",
                    agent,
                    "my_runtime",
                )],
                vec![generate_test_deleted_workload_with_params(
                    agent.to_string(),
                    "workload X".to_string(),
                )],
            )
            .await;
        assert!(update_workload_result.is_ok());

        let commander_senders_map = ClientSendersMap::new();
        let handle = forward_from_ankaios_to_proto(
            &agent_senders_map,
            &commander_senders_map,
            &mut manager_receiver,
        );

        // The receiver in the agent receives the message and terminates the infinite waiting-loop.
        drop(to_manager);
        join!(handle).0;

        //if this returns the test is successful
        let result = agent_rx.recv().await.unwrap().unwrap();

        assert!(matches!(
            result.from_server_enum,
            // We don't need to check the exact object, this will be checked in the test for distribute_workloads_to_agents
            Some(FromServerEnum::UpdateWorkload(_))
        ))
    }

    #[tokio::test]
    async fn utest_from_server_proxy_forward_from_ankaios_to_proto_update_workload_state() {
        let (to_manager, mut manager_receiver, _, mut agent_rx, agent_senders_map) =
            create_test_setup(fixtures::AGENT_NAMES[0]);

        let update_workload_state_result = to_manager
            .update_workload_state(vec![generate_test_workload_state_with_agent(
                fixtures::WORKLOAD_NAMES[0],
                fixtures::AGENT_NAMES[1], // different agent
                ExecutionStateSpec::running(),
            )])
            .await;
        assert!(update_workload_state_result.is_ok());

        let commander_senders_map = ClientSendersMap::new();
        let handle = forward_from_ankaios_to_proto(
            &agent_senders_map,
            &commander_senders_map,
            &mut manager_receiver,
        );

        // The receiver in the agent receives the message and terminates the infinite waiting-loop.
        drop(to_manager);
        join!(handle).0;

        //if this returns the test is successful
        let result = agent_rx.recv().await.unwrap().unwrap();

        assert!(matches!(
            result.from_server_enum,
            // We don't need to check the exact object, this will be checked in the test for distribute_workloads_to_agents
            Some(FromServerEnum::UpdateWorkloadState(_))
        ))
    }

    // [utest->swdd~grpc-client-forwards-from-server-messages-to-agent~1]
    #[tokio::test]
    async fn utest_from_server_proxy_forward_from_proto_to_ankaios_handles_missing_agent_reply() {
        let (to_agent, mut agent_receiver) =
            mpsc::channel::<from_server_interface::FromServer>(common::CHANNEL_CAPACITY);

        // simulate the reception of an update workload grpc from server message
        let mut mock_grpc_ex_request_streaming =
            MockGRPCFromServerStreaming::new(LinkedList::from([
                Some(FromServer {
                    from_server_enum: None,
                }),
                None,
            ]));

        // forwards from proto to ankaios
        let forward_result = tokio::spawn(async move {
            forward_from_proto_to_ankaios(&mut mock_grpc_ex_request_streaming, &to_agent).await
        })
        .await;
        assert!(forward_result.is_ok());

        // pick received from server message
        let result = agent_receiver.recv().await;

        assert_eq!(result, None);
    }

    // [utest->swdd~grpc-client-forwards-from-server-messages-to-agent~1]
    #[tokio::test]
    async fn utest_from_server_proxy_forward_from_proto_to_ankaios_handles_incorrect_added_workloads()
     {
        let (to_agent, mut agent_receiver) =
            mpsc::channel::<from_server_interface::FromServer>(common::CHANNEL_CAPACITY);

        let mut workload: Workload = generate_test_workload().into();
        workload.dependencies = Some(Dependencies {
            dependencies: HashMap::from([(fixtures::WORKLOAD_NAMES[1].to_string(), -1)]), // Set invalid AddCondition
        });
        let added_workload = grpc_api::AddedWorkload {
            workload: Some(workload),
            ..Default::default()
        };

        // simulate the reception of an update workload grpc from server message
        let mut mock_grpc_ex_request_streaming =
            MockGRPCFromServerStreaming::new(LinkedList::from([
                Some(FromServer {
                    from_server_enum: Some(FromServerEnum::UpdateWorkload(UpdateWorkload {
                        added_workloads: vec![added_workload],
                        deleted_workloads: vec![],
                    })),
                }),
                None,
            ]));

        // forwards from proto to ankaios
        let forward_result = tokio::spawn(async move {
            forward_from_proto_to_ankaios(&mut mock_grpc_ex_request_streaming, &to_agent).await
        })
        .await;
        assert!(forward_result.is_ok());

        // pick received from server message
        let result = agent_receiver.recv().await;

        assert_eq!(result, None);
    }

    // [utest->swdd~grpc-client-forwards-from-server-messages-to-agent~1]
    #[tokio::test]
    async fn utest_from_server_proxy_forward_from_proto_to_ankaios_handles_incorrect_deleted_workloads()
     {
        let (to_agent, mut agent_receiver) =
            mpsc::channel::<from_server_interface::FromServer>(common::CHANNEL_CAPACITY);

        let workload: grpc_api::DeletedWorkload = grpc_api::DeletedWorkload {
            instance_name: Some(WorkloadInstanceName {
                workload_name: "name".to_string(),
                ..Default::default()
            }),
            dependencies: [("name".into(), -1)].into(),
        };

        // simulate the reception of an update workload grpc from server message
        let mut mock_grpc_ex_request_streaming =
            MockGRPCFromServerStreaming::new(LinkedList::from([
                Some(FromServer {
                    from_server_enum: Some(FromServerEnum::UpdateWorkload(UpdateWorkload {
                        added_workloads: vec![],
                        deleted_workloads: vec![workload],
                    })),
                }),
                None,
            ]));

        // forwards from proto to ankaios
        let forward_result = tokio::spawn(async move {
            forward_from_proto_to_ankaios(&mut mock_grpc_ex_request_streaming, &to_agent).await
        })
        .await;
        assert!(forward_result.is_ok());

        // pick received from server message
        let result = agent_receiver.recv().await;

        assert_eq!(result, None);
    }

    // [utest->swdd~grpc-client-forwards-from-server-messages-to-agent~1]
    #[tokio::test]
    async fn utest_from_server_proxy_forward_from_proto_to_ankaios_update_workload() {
        let (to_agent, mut agent_receiver) =
            mpsc::channel::<from_server_interface::FromServer>(common::CHANNEL_CAPACITY);

        // simulate the reception of an update workload grpc from server message
        let mut mock_grpc_ex_request_streaming =
            MockGRPCFromServerStreaming::new(LinkedList::from([
                Some(FromServer {
                    from_server_enum: Some(FromServerEnum::UpdateWorkload(
                        UpdateWorkload::default(),
                    )),
                }),
                None,
            ]));

        // forwards from proto to ankaios
        let forward_result = tokio::spawn(async move {
            forward_from_proto_to_ankaios(&mut mock_grpc_ex_request_streaming, &to_agent).await
        })
        .await;
        assert!(forward_result.is_ok());

        // pick received from server message
        let result = agent_receiver.recv().await.unwrap();

        assert!(matches!(
            result,
            // We don't need to check the exact object, this will be checked in the test for distribute_workloads_to_agents
            from_server_interface::FromServer::UpdateWorkload(_)
        ));
    }

    // [utest->swdd~grpc-client-forwards-from-server-messages-to-agent~1]
    #[tokio::test]
    async fn utest_from_server_proxy_forward_from_proto_to_ankaios_update_workload_state() {
        let (to_agent, mut agent_receiver) =
            mpsc::channel::<from_server_interface::FromServer>(common::CHANNEL_CAPACITY);

        // simulate the reception of an update workload state grpc from server message
        let mut mock_grpc_ex_request_streaming =
            MockGRPCFromServerStreaming::new(LinkedList::from([
                Some(FromServer {
                    from_server_enum: Some(FromServerEnum::UpdateWorkloadState(
                        grpc_api::UpdateWorkloadState::default(),
                    )),
                }),
                None,
            ]));

        // forwards from proto to ankaios
        let forward_result = tokio::spawn(async move {
            forward_from_proto_to_ankaios(&mut mock_grpc_ex_request_streaming, &to_agent).await
        })
        .await;
        assert!(forward_result.is_ok());

        // pick received from server message
        let result = agent_receiver.recv().await.unwrap();

        assert!(matches!(
            result,
            // We don't need to check the exact object, this will be checked in the test for distribute_workloads_to_agents
            from_server_interface::FromServer::UpdateWorkloadState(_)
        ));
    }

    #[tokio::test]
    async fn utest_distribute_workloads_to_agents_shall_distribute_workloads_to_existing_agents() {
        let agent_name = "agent_X";
        let (_, _, _, mut agent_rx, agent_senders) = create_test_setup(agent_name);

        join!(super::distribute_workloads_to_agents(
            &agent_senders,
            vec![generate_test_workload_named_with_params(
                fixtures::WORKLOAD_NAMES[0],
                agent_name,
                fixtures::RUNTIME_NAMES[0]
            )],
            vec![]
        ))
        .0;

        let result = agent_rx.recv().await.unwrap().unwrap();

        // shall receive update workload from server message
        assert!(matches!(
            result.from_server_enum,
            Some(FromServerEnum::UpdateWorkload(_))
        ))
    }

    #[tokio::test]
    async fn utest_distribute_workloads_to_agents_shall_not_distribute_workloads_to_non_existing_agents()
     {
        let agent_name = "agent_X";
        let (_, _, _, mut agent_rx, agent_senders) = create_test_setup(agent_name);

        join!(super::distribute_workloads_to_agents(
            &agent_senders,
            vec![generate_test_workload_named_with_params(
                fixtures::WORKLOAD_NAMES[0],
                "non_existing_agent",
                fixtures::RUNTIME_NAMES[0]
            )],
            vec![]
        ))
        .0;

        // shall not receive any from server message
        assert!(matches!(agent_rx.try_recv(), Err(TryRecvError::Empty)))
    }

    #[tokio::test]
    async fn utest_distribute_workload_states_to_agents_shall_distribute_workload_states_from_other_agents()
     {
        let agent_name = "agent_X";
        let (_, _, _, mut agent_rx, agent_senders) = create_test_setup(agent_name);

        join!(super::distribute_workload_states_to_agents(
            &agent_senders,
            vec![generate_test_workload_state_with_agent(
                fixtures::WORKLOAD_NAMES[0],
                "other_agent",
                ExecutionStateSpec::running()
            )],
        ))
        .0;

        let result = agent_rx.recv().await.unwrap().unwrap();

        // shall receive update workload from server message
        assert!(matches!(
            result.from_server_enum,
            Some(FromServerEnum::UpdateWorkloadState(_))
        ))
    }

    #[tokio::test]
    async fn utest_from_server_proxy_forward_from_ankaios_to_proto_complete_state() {
        let agent_name: &str = "agent_X";
        let (to_manager, mut manager_receiver, _, mut agent_rx, agent_senders_map) =
            create_test_setup(agent_name);

        let mut startup_workloads = HashMap::<String, Workload>::new();
        startup_workloads.insert(
            String::from(fixtures::WORKLOAD_NAMES[0]),
            generate_test_workload_with_params(agent_name, fixtures::RUNTIME_NAMES[0]).into(),
        );

        let my_request_id = "my_request_id".to_owned();
        let prefixed_my_request_id = format!("{agent_name}@{my_request_id}");

        let test_complete_state = CompleteState {
            desired_state: Some(State {
                workloads: Some(WorkloadMap {
                    workloads: startup_workloads.clone(),
                }),
                ..Default::default()
            }),
            ..Default::default()
        };

        let complete_state_result = to_manager
            .complete_state(prefixed_my_request_id, test_complete_state.clone(), None)
            .await;
        assert!(complete_state_result.is_ok());

        let commander_senders_map = ClientSendersMap::new();
        let handle = forward_from_ankaios_to_proto(
            &agent_senders_map,
            &commander_senders_map,
            &mut manager_receiver,
        );

        // The receiver in the agent receives the message and terminates the infinite waiting-loop.
        drop(to_manager);
        join!(handle).0;

        //if this returns the test is successful
        let result = agent_rx.recv().await.unwrap().unwrap();

        assert!(matches!(
            result.from_server_enum,
            Some(FromServerEnum::Response(Response {
                request_id,
                response_content: Some(ResponseContent::CompleteStateResponse(complete_state))

            })) if request_id == my_request_id
            && matches!(
                &*complete_state,
                CompleteStateResponse{
                    complete_state: Some(ank_base::CompleteState{desired_state: Some(desired_state), ..},),
                    ..
                } if *desired_state == test_complete_state.desired_state.unwrap())
        ));
    }

    #[tokio::test]
    // [utest->swdd~grpc-server-forwards-responses-to-commander~1]
    async fn utest_from_server_proxy_forward_from_ankaios_to_proto_response_to_commander() {
        let commander_name = "commander-conn-1";
        let (to_manager, mut manager_receiver) =
            mpsc::channel::<from_server_interface::FromServer>(common::CHANNEL_CAPACITY);
        let (commander_tx, mut commander_rx) =
            mpsc::channel::<Result<FromServer, tonic::Status>>(common::CHANNEL_CAPACITY);

        // No agents are connected, only a commander application.
        let agent_senders_map = ClientSendersMap::new();
        let commander_senders_map = ClientSendersMap::new();
        commander_senders_map.insert(commander_name, commander_tx);

        let my_request_id = "my_request_id".to_owned();
        let prefixed_my_request_id = format!("{commander_name}@{my_request_id}");

        let complete_state_result = to_manager
            .complete_state(prefixed_my_request_id, CompleteState::default(), None)
            .await;
        assert!(complete_state_result.is_ok());
        drop(to_manager);

        forward_from_ankaios_to_proto(
            &agent_senders_map,
            &commander_senders_map,
            &mut manager_receiver,
        )
        .await;

        let result = commander_rx.recv().await.unwrap().unwrap();

        assert!(matches!(
            result.from_server_enum,
            Some(FromServerEnum::Response(Response {
                request_id,
                ..
            })) if request_id == my_request_id
        ));
    }

    #[tokio::test]
    async fn utest_from_server_proxy_forward_from_ankaios_to_proto_logs_request() {
        let (to_manager, mut manager_receiver) =
            mpsc::channel::<from_server_interface::FromServer>(common::CHANNEL_CAPACITY);
        let (agent_1_tx, mut agent_1_rx) = mpsc::channel(common::CHANNEL_CAPACITY);
        let (agent_2_tx, mut agent_2_rx) = mpsc::channel(common::CHANNEL_CAPACITY);

        let agent_senders_map = ClientSendersMap::new();
        agent_senders_map.insert(fixtures::AGENT_NAMES[0], agent_1_tx);
        agent_senders_map.insert(fixtures::AGENT_NAMES[1], agent_2_tx);

        let my_request_id = "my_request_id";

        let complete_state_result = to_manager
            .logs_request(
                my_request_id.into(),
                ank_base::LogsRequest {
                    workload_names: vec![
                        WorkloadInstanceName {
                            workload_name: fixtures::WORKLOAD_NAMES[0].into(),
                            agent_name: fixtures::AGENT_NAMES[0].into(),
                            id: fixtures::WORKLOAD_IDS[0].into(),
                        },
                        WorkloadInstanceName {
                            workload_name: fixtures::WORKLOAD_NAMES[1].into(),
                            agent_name: fixtures::AGENT_NAMES[1].into(),
                            id: fixtures::WORKLOAD_IDS[1].into(),
                        },
                    ],
                    follow: Some(true),
                    tail: Some(10),
                    since: None,
                    until: None,
                },
            )
            .await;
        assert!(complete_state_result.is_ok());
        drop(to_manager);

        let commander_senders_map = ClientSendersMap::new();
        forward_from_ankaios_to_proto(
            &agent_senders_map,
            &commander_senders_map,
            &mut manager_receiver,
        )
        .await;
        drop(agent_senders_map);

        assert!(matches!(
            agent_1_rx.recv().await.unwrap().unwrap().from_server_enum,
            Some(FromServerEnum::LogsRequest(
                    grpc_api::LogsRequest{
                        request_id,
                        logs_request: Some(ank_base::LogsRequest{ workload_names, follow, tail, since, until }) }))
                if request_id == my_request_id
                   && workload_names == vec![WorkloadInstanceName{ workload_name: fixtures::WORKLOAD_NAMES[0].into(), agent_name: fixtures::AGENT_NAMES[0].into(), id: fixtures::WORKLOAD_IDS[0].into() }]
                   && follow == Some(true) && tail == Some(10) && since.is_none() && until.is_none()
        ));
        assert!(agent_1_rx.recv().await.is_none());
        assert!(matches!(
            agent_2_rx.recv().await.unwrap().unwrap().from_server_enum,
            Some(FromServerEnum::LogsRequest(
                    grpc_api::LogsRequest{
                        request_id,
                        logs_request: Some(ank_base::LogsRequest{ workload_names, follow, tail, since, until }) }))
                if request_id == my_request_id
                   && workload_names == vec![WorkloadInstanceName{ workload_name: fixtures::WORKLOAD_NAMES[1].into(), agent_name: fixtures::AGENT_NAMES[1].into(), id: fixtures::WORKLOAD_IDS[1].into() }]
                   && follow == Some(true) && tail == Some(10) && since.is_none() && until.is_none()
        ));
        assert!(agent_2_rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn utest_from_server_proxy_forward_from_ankaios_to_proto_logs_cancel_request() {
        let (to_manager, mut manager_receiver) =
            mpsc::channel::<from_server_interface::FromServer>(common::CHANNEL_CAPACITY);
        let (agent_1_tx, mut agent_1_rx) = mpsc::channel(common::CHANNEL_CAPACITY);
        let (agent_2_tx, mut agent_2_rx) = mpsc::channel(common::CHANNEL_CAPACITY);

        let agent_senders_map = ClientSendersMap::new();
        agent_senders_map.insert(fixtures::AGENT_NAMES[0], agent_1_tx);
        agent_senders_map.insert(fixtures::AGENT_NAMES[1], agent_2_tx);

        let my_request_id = "my_request_id";

        let complete_state_result = to_manager.logs_cancel_request(my_request_id.into()).await;
        assert!(complete_state_result.is_ok());
        drop(to_manager);

        let commander_senders_map = ClientSendersMap::new();
        forward_from_ankaios_to_proto(
            &agent_senders_map,
            &commander_senders_map,
            &mut manager_receiver,
        )
        .await;
        drop(agent_senders_map);

        assert!(matches!(
            agent_1_rx.recv().await.unwrap().unwrap().from_server_enum,
            Some(FromServerEnum::LogsCancelRequest(
                grpc_api::LogsCancelRequest{ request_id }
            )) if request_id == my_request_id
        ));
        assert!(agent_1_rx.recv().await.is_none());
        assert!(matches!(
            agent_2_rx.recv().await.unwrap().unwrap().from_server_enum,
            Some(FromServerEnum::LogsCancelRequest(
                grpc_api::LogsCancelRequest{ request_id }
            )) if request_id == my_request_id
        ));
        assert!(agent_2_rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn utest_from_server_proxy_forward_from_proto_to_ankaios_response() {
        let agent_name = "fake_agent";
        let (to_agent, mut agent_receiver) =
            mpsc::channel::<from_server_interface::FromServer>(common::CHANNEL_CAPACITY);

        let mut startup_workloads = HashMap::<String, Workload>::new();
        startup_workloads.insert(
            String::from(fixtures::WORKLOAD_NAMES[0]),
            generate_test_workload_with_params(agent_name, fixtures::RUNTIME_NAMES[0]).into(),
        );

        let my_request_id = "my_request_id".to_owned();

        let test_complete_state = CompleteState {
            desired_state: Some(State {
                workloads: Some(WorkloadMap {
                    workloads: startup_workloads.clone(),
                }),
                ..Default::default()
            }),
            ..Default::default()
        };

        let proto_complete_state = CompleteState {
            desired_state: test_complete_state.desired_state.clone(),
            ..Default::default()
        };

        let proto_response = Response {
            request_id: my_request_id.clone(),
            response_content: Some(ResponseContent::CompleteStateResponse(Box::new(
                CompleteStateResponse {
                    complete_state: Some(proto_complete_state),
                    ..Default::default()
                },
            ))),
        };

        // simulate the reception of an update workload state grpc from server message
        let mut mock_grpc_ex_request_streaming =
            MockGRPCFromServerStreaming::new(LinkedList::from([
                Some(FromServer {
                    from_server_enum: Some(FromServerEnum::Response(proto_response)),
                }),
                None,
            ]));

        // forwards from proto to ankaios
        let forward_result = tokio::spawn(async move {
            forward_from_proto_to_ankaios(&mut mock_grpc_ex_request_streaming, &to_agent).await
        })
        .await;
        assert!(forward_result.is_ok());

        // pick received from server message
        let result = agent_receiver.recv().await.unwrap();

        let expected_test_complete_state = test_complete_state.clone();

        assert!(matches!(
            result,
            from_server_interface::FromServer::Response(Response {
                request_id,
                response_content: Some(ResponseContent::CompleteStateResponse(
                    complete_state
                ))
            }) if request_id == my_request_id
                && matches!(
                    &*complete_state,
                    CompleteStateResponse{
                        complete_state: Some(complete_state),
                         ..
                    } if complete_state.desired_state == expected_test_complete_state.desired_state
                        && complete_state.workload_states == expected_test_complete_state.workload_states)
        ));
    }

    #[tokio::test]
    async fn utest_from_server_proxy_forward_from_proto_to_ankaios_logs_request() {
        let agent_name = "fake_agent";
        let (to_agent, mut agent_receiver) =
            mpsc::channel::<from_server_interface::FromServer>(common::CHANNEL_CAPACITY);

        let mut startup_workloads = HashMap::<String, Workload>::new();
        startup_workloads.insert(
            String::from(fixtures::WORKLOAD_NAMES[0]),
            generate_test_workload_with_params(agent_name, fixtures::RUNTIME_NAMES[0]).into(),
        );

        let my_request_id = "my_request_id".to_owned();

        let logs_request_content = ank_base::LogsRequest {
            workload_names: vec![WorkloadInstanceName {
                workload_name: fixtures::WORKLOAD_NAMES[0].into(),
                agent_name: agent_name.into(),
                id: fixtures::WORKLOAD_IDS[0].into(),
            }],
            follow: Some(true),
            tail: Some(10),
            since: None,
            until: None,
        };

        let logs_request = grpc_api::LogsRequest {
            request_id: my_request_id.clone(),
            logs_request: Some(logs_request_content),
        };

        // simulate the reception of an update workload state grpc from server message
        let mut mock_grpc_ex_request_streaming =
            MockGRPCFromServerStreaming::new(LinkedList::from([
                Some(FromServer {
                    from_server_enum: Some(FromServerEnum::LogsRequest(logs_request)),
                }),
                None,
            ]));

        // forwards from proto to ankaios
        let forward_result = tokio::spawn(async move {
            forward_from_proto_to_ankaios(&mut mock_grpc_ex_request_streaming, &to_agent).await
        })
        .await;
        assert!(forward_result.is_ok());

        // pick received from server message
        let result = agent_receiver.recv().await.unwrap();

        assert!(matches!(
            result,
            from_server_interface::FromServer::LogsRequest(
                request_id,
                LogsRequest {
                    workload_names,
                    follow,
                    tail,
                    since,
                    until
                }
            ) if request_id == my_request_id && workload_names == vec![WorkloadInstanceName{agent_name: agent_name.to_string(), workload_name: fixtures::WORKLOAD_NAMES[0].to_string(), id: fixtures::WORKLOAD_IDS[0].to_string()}] && follow == Some(true) && tail == Some(10) &&since.is_none() && until.is_none()
        ));
    }

    #[tokio::test]
    async fn utest_from_server_proxy_forward_from_proto_to_ankaios_empty_logs_request() {
        let agent_name = "fake_agent";
        let (to_agent, mut agent_receiver) =
            mpsc::channel::<from_server_interface::FromServer>(common::CHANNEL_CAPACITY);

        let mut startup_workloads = HashMap::<String, Workload>::new();
        startup_workloads.insert(
            String::from(fixtures::WORKLOAD_NAMES[0]),
            generate_test_workload_with_params(agent_name, fixtures::RUNTIME_NAMES[0]).into(),
        );

        let my_request_id = "my_request_id".to_owned();

        let logs_request = grpc_api::LogsRequest {
            request_id: my_request_id.clone(),
            logs_request: None,
        };

        // simulate the reception of an update workload state grpc from server message
        let mut mock_grpc_ex_request_streaming =
            MockGRPCFromServerStreaming::new(LinkedList::from([
                Some(FromServer {
                    from_server_enum: Some(FromServerEnum::LogsRequest(logs_request)),
                }),
                None,
            ]));

        // forwards from proto to ankaios
        let forward_result = tokio::spawn(async move {
            forward_from_proto_to_ankaios(&mut mock_grpc_ex_request_streaming, &to_agent).await
        })
        .await;
        assert!(forward_result.is_ok());

        // pick received from server message
        let result = agent_receiver.recv().await;

        assert!(result.is_none());
    }

    #[tokio::test]
    async fn utest_from_server_proxy_forward_from_proto_to_ankaios_logs_cancel_request() {
        let (to_agent, mut agent_receiver) =
            mpsc::channel::<from_server_interface::FromServer>(common::CHANNEL_CAPACITY);

        let my_request_id = "my_request_id".to_owned();

        let logs_cancel_request = grpc_api::LogsCancelRequest {
            request_id: my_request_id.clone(),
        };

        // simulate the reception of an update workload state grpc from server message
        let mut mock_grpc_ex_request_streaming =
            MockGRPCFromServerStreaming::new(LinkedList::from([
                Some(FromServer {
                    from_server_enum: Some(FromServerEnum::LogsCancelRequest(logs_cancel_request)),
                }),
                None,
            ]));

        // forwards from proto to ankaios
        let forward_result = tokio::spawn(async move {
            forward_from_proto_to_ankaios(&mut mock_grpc_ex_request_streaming, &to_agent).await
        })
        .await;
        assert!(forward_result.is_ok());

        // pick received from server message
        let result = agent_receiver.recv().await.unwrap();

        assert!(matches!(
            result,
            from_server_interface::FromServer::LogsCancelRequest(request_id)
                if request_id == my_request_id
        ));
    }
}
