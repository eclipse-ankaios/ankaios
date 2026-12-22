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

#[cfg(test)]
mod grpc_tests {
    use ankaios_api::ank_base::{CompleteState, CompleteStateRequest, Request, RequestContent};
    use common::{
        commands::{self},
        communications_client::CommunicationsClient,
        communications_error::CommunicationMiddlewareError,
        communications_server::{CommunicationsServer, ServerConnection},
        config::ServerUrl,
        from_server_interface::{FromServer, FromServerInterface, FromServerSender},
        to_server_interface::{ToServer, ToServerInterface, ToServerReceiver, ToServerSender},
    };
    use grpc::{
        AgentHello, CommanderHello, Goodbye, ToServer as ProtoToServer,
        agent_connection_client::AgentConnectionClient,
        cli_connection_client::CliConnectionClient,
        client::GRPCCommunicationsClient,
        command_connection_client::CommandConnectionClient,
        from_server::FromServerEnum,
        security::{self, PemFileType, TLSConfig, read_pem_file},
        server::GRPCCommunicationsServer,
        to_server::ToServerEnum,
    };

    use std::{
        collections::HashMap,
        fs::File,
        io::{self, Write},
        net::TcpListener,
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        time::Duration,
    };

    use hyper_util::rt::TokioIo;
    use tempfile::TempDir;
    use tokio::{
        net::{TcpStream, UnixStream},
        sync::mpsc,
        task::JoinHandle,
        time::timeout,
    };
    use tokio_stream::wrappers::ReceiverStream;
    use tonic::transport::{Channel, Endpoint};
    use tower::service_fn;

    /* 10 years validity issued at 08/16/2024 check validity if tests are failing */
    static TEST_CA_PEM_CONTENT: &str = r#"-----BEGIN CERTIFICATE-----
MIHkMIGXAhRMeqnC4+qqaKLagAUS/RggNDVchjAFBgMrZXAwFTETMBEGA1UEAwwK
YW5rYWlvcy1jYTAeFw0yNDA4MTYwNjU4MjdaFw0zNDA4MTQwNjU4MjdaMBUxEzAR
BgNVBAMMCmFua2Fpb3MtY2EwKjAFBgMrZXADIQA3fV1T+TmFk8gbfzqZhB0eBG/3
Eq61KW+IicNqPzKryTAFBgMrZXADQQARo03ctiN0L/Yf/E5JyPfYKEJmHp68oTCE
OOFEltK0W1ELLbj1gWLXPl4Mvk4kzW11U6MbhZkC+rlyPLeCwEsI
-----END CERTIFICATE-----"#;

    /* 10 years validity issued at 08/16/2024 check validity if tests are failing */
    static TEST_SERVER_CRT_PEM_CONTENT: &str = r#"-----BEGIN CERTIFICATE-----
MIIBdzCCASmgAwIBAgIUS+SXK6U3lZzi/QfnpB3DpqKCOe0wBQYDK2VwMBUxEzAR
BgNVBAMMCmFua2Fpb3MtY2EwHhcNMjQwODE2MDY1OTAyWhcNMzQwODE0MDY1OTAy
WjAVMRMwEQYDVQQDDAphbmstc2VydmVyMCowBQYDK2VwAyEA4akE5WnPNIdvSMaD
tnJuvdsYPgLy3Rc6ctMakxKyWhajgYowgYcwFQYDVR0RBA4wDIIKYW5rLXNlcnZl
cjATBgNVHSUEDDAKBggrBgEFBQcDATAdBgNVHQ4EFgQUzT3ANfgJIwcHXA2MZ0QO
1tKIJYMwOgYDVR0jBDMwMaEZpBcwFTETMBEGA1UEAwwKYW5rYWlvcy1jYYIUTHqp
wuPqqmii2oAFEv0YIDQ1XIYwBQYDK2VwA0EACN07XiHoLRER4lYiiVg10ivZFvOz
NCiOdne3Z1bt8u8qOM8sxlHe83iJ1KqvtXs3VbF+tPSxa4Z0r+UQABMsBA==
-----END CERTIFICATE-----"#;

    static TEST_SERVER_KEY_PEM_CONTENT: &str = r#"-----BEGIN PRIVATE KEY-----
MC4CAQAwBQYDK2VwBCIEIKuTRWL66qD94qMHXiMyFAephAYmzW/VfqJLbz1b6H9r
-----END PRIVATE KEY-----"#;

    /* 10 years validity issued at 08/16/2024 check validity if tests are failing
    make sure to create the cert with DNS.1 = * as alt_name otherwise failing tests
    because of various chosen agent names inside tests */
    static TEST_AGENT_CRT_PEM_CONTENT: &str = r#"-----BEGIN CERTIFICATE-----
MIIBbDCCAR6gAwIBAgIUFkWTHz6ubW5z5nfte9/Wa1222EkwBQYDK2VwMBUxEzAR
BgNVBAMMCmFua2Fpb3MtY2EwHhcNMjQwODE2MDcyNzU3WhcNMzQwODE0MDcyNzU3
WjAUMRIwEAYDVQQDDAlhbmstYWdlbnQwKjAFBgMrZXADIQCvkIQ4B65816VA3j4M
CnzOZC0kOWMctkcZMPVm1uUegKOBgDB+MAwGA1UdEQQFMAOCASowEwYDVR0lBAww
CgYIKwYBBQUHAwIwHQYDVR0OBBYEFEH5jfzXk7NMt0f+xqp5E9RqFfVzMDoGA1Ud
IwQzMDGhGaQXMBUxEzARBgNVBAMMCmFua2Fpb3MtY2GCFEx6qcLj6qpootqABRL9
GCA0NVyGMAUGAytlcANBACicGC31XThTDVmilA6TCKSj+u01trwKh5kvUCgTR34V
T86DBxLPqUn6wC4klFU9vFQBNvEBcGgrRJlmrSEb4gY=
-----END CERTIFICATE-----"#;

    static TEST_AGENT_KEY_PEM_CONTENT: &str = r#"-----BEGIN PRIVATE KEY-----
MC4CAQAwBQYDK2VwBCIEIEh9h5xlFPq+jw5UWhWD1y4rz51jg28qquc05UskC2PV
-----END PRIVATE KEY-----"#;

    /* 10 years validity issued at 08/16/2024 check validity if tests are failing */
    static TEST_CLI_CRT_PEM_CONTENT: &str = r#"-----BEGIN CERTIFICATE-----
MIIBaTCCARugAwIBAgIUPVofRMnPbUO+G3SKGvzWuBJcK+YwBQYDK2VwMBUxEzAR
BgNVBAMMCmFua2Fpb3MtY2EwHhcNMjQwODE2MDY1OTU2WhcNMzQwODE0MDY1OTU2
WjAOMQwwCgYDVQQDDANhbmswKjAFBgMrZXADIQCeIh2/waLl3MQJoTq8n9zFIi58
o0acX5ByX9IRDHBzG6OBgzCBgDAOBgNVHREEBzAFggNhbmswEwYDVR0lBAwwCgYI
KwYBBQUHAwIwHQYDVR0OBBYEFNSsV4GwsSWTxecmQ5wvY99Ei5y+MDoGA1UdIwQz
MDGhGaQXMBUxEzARBgNVBAMMCmFua2Fpb3MtY2GCFEx6qcLj6qpootqABRL9GCA0
NVyGMAUGAytlcANBAHK4j36evJ3NVIz7K/AdUyz9ZYXwYecjV3BtZqwFF4dqJWqW
yfe14kBC0Dk6J90fbktfPs9VT7VdJ3u4xhcddAQ=
-----END CERTIFICATE-----"#;

    static TEST_CLI_KEY_PEM_CONTENT: &str = r#"-----BEGIN PRIVATE KEY-----
MC4CAQAwBQYDK2VwBCIEILwDB7W+KEw+UkzfOQA9ghy70Em4ubdS42DLkDmdmYyb
-----END PRIVATE KEY-----"#;

    pub struct TestPEMFilesPackage {
        // The directory and everything inside it will be automatically deleted once the returned TempDir is destroyed.
        pub _working_dir: TempDir,
        pub ca_pem_file_path: PathBuf,
        pub server_pem_file_path: PathBuf,
        pub server_key_pem_file_path: PathBuf,
        pub agent_pem_file_path: PathBuf,
        pub agent_key_pem_file_path: PathBuf,
        pub cli_pem_file_path: PathBuf,
        pub cli_key_pem_file_path: PathBuf,
    }

    impl TestPEMFilesPackage {
        pub fn new() -> Result<Self, io::Error> {
            let working_dir = TempDir::new()?;
            let ca_pem_file_path = working_dir.path().join("ca.pem");
            let mut ca_pem_file = File::create(ca_pem_file_path.as_path())?;
            ca_pem_file.write_all(TEST_CA_PEM_CONTENT.as_bytes())?;
            // ensure that all in-memory data reaches the filesystem before returning to prevent probable concurrency issues.
            ca_pem_file.sync_all()?;

            let server_pem_file_path = working_dir.path().join("server.pem");
            let mut server_pem_file = File::create(server_pem_file_path.as_path())?;
            server_pem_file.write_all(TEST_SERVER_CRT_PEM_CONTENT.as_bytes())?;
            server_pem_file.sync_all()?;

            let server_key_pem_file_path = working_dir.path().join("server-key.pem");
            let mut server_key_pem_file = File::create(server_key_pem_file_path.as_path())?;
            server_key_pem_file.write_all(TEST_SERVER_KEY_PEM_CONTENT.as_bytes())?;
            let mut server_key_permissions = server_key_pem_file.metadata()?.permissions();
            server_key_permissions.set_mode(0o600);
            server_key_pem_file.set_permissions(server_key_permissions)?;
            server_key_pem_file.sync_all()?;

            let agent_pem_file_path = working_dir.path().join("agent.pem");
            let mut agent_pem_file = File::create(agent_pem_file_path.as_path())?;
            agent_pem_file.write_all(TEST_AGENT_CRT_PEM_CONTENT.as_bytes())?;
            agent_pem_file.sync_all()?;

            let agent_key_pem_file_path = working_dir.path().join("agent-key.pem");
            let mut agent_key_pem_file = File::create(agent_key_pem_file_path.as_path())?;
            agent_key_pem_file.write_all(TEST_AGENT_KEY_PEM_CONTENT.as_bytes())?;
            let mut agent_key_permissions = agent_key_pem_file.metadata()?.permissions();
            agent_key_permissions.set_mode(0o600);
            agent_key_pem_file.set_permissions(agent_key_permissions)?;
            agent_key_pem_file.sync_all()?;

            let cli_pem_file_path = working_dir.path().join("cli.pem");
            let mut cli_pem_file = File::create(cli_pem_file_path.as_path())?;
            cli_pem_file.write_all(TEST_CLI_CRT_PEM_CONTENT.as_bytes())?;
            cli_pem_file.sync_all()?;

            let cli_key_pem_file_path = working_dir.path().join("cli-key.pem");
            let mut cli_key_pem_file = File::create(cli_key_pem_file_path.as_path())?;
            cli_key_pem_file.write_all(TEST_CLI_KEY_PEM_CONTENT.as_bytes())?;
            let mut cli_key_permissions = cli_key_pem_file.metadata()?.permissions();
            cli_key_permissions.set_mode(0o600);
            cli_key_pem_file.set_permissions(cli_key_permissions)?;
            cli_key_pem_file.sync_all()?;

            Ok(Self {
                _working_dir: working_dir,
                ca_pem_file_path,
                server_pem_file_path,
                server_key_pem_file_path,
                agent_pem_file_path,
                agent_key_pem_file_path,
                cli_pem_file_path,
                cli_key_pem_file_path,
            })
        }

        pub fn get_server_tls_config(&self) -> TLSConfig {
            TLSConfig {
                ca_pem: read_pem_file(&self.ca_pem_file_path, PemFileType::Certificate).unwrap(),
                crt_pem: read_pem_file(&self.server_pem_file_path, PemFileType::Certificate)
                    .unwrap(),
                key_pem: read_pem_file(&self.server_key_pem_file_path, PemFileType::PrivateKey)
                    .unwrap(),
            }
        }
        pub fn get_agent_tls_config(&self) -> TLSConfig {
            TLSConfig {
                ca_pem: read_pem_file(&self.ca_pem_file_path, PemFileType::Certificate).unwrap(),
                crt_pem: read_pem_file(&self.agent_pem_file_path, PemFileType::Certificate)
                    .unwrap(),
                key_pem: read_pem_file(&self.agent_key_pem_file_path, PemFileType::PrivateKey)
                    .unwrap(),
            }
        }
        pub fn get_cli_tls_config(&self) -> TLSConfig {
            TLSConfig {
                ca_pem: read_pem_file(&self.ca_pem_file_path, PemFileType::Certificate).unwrap(),
                crt_pem: read_pem_file(&self.cli_pem_file_path, PemFileType::Certificate).unwrap(),
                key_pem: read_pem_file(&self.cli_key_pem_file_path, PemFileType::PrivateKey)
                    .unwrap(),
            }
        }
    }

    enum CommunicationType {
        Cli,
        Agent,
    }

    // Lets the OS pick a currently free port. Hardcoded ports lie inside the ephemeral port
    // range and can be occupied by unrelated outgoing connections on busy machines (e.g. CI),
    // which makes the server bind fail and the test fail sporadically.
    fn get_free_port() -> u16 {
        TcpListener::bind("0.0.0.0:0")
            .and_then(|listener| listener.local_addr())
            .map(|addr| addr.port())
            .expect("Could not get a free port from the OS.")
    }

    // Waits until the gRPC server accepts TCP connections. Returns false if the server
    // stopped before, e.g. because binding the port failed.
    async fn wait_for_grpc_server(
        port: u16,
        grpc_server_task: &JoinHandle<Result<(), CommunicationMiddlewareError>>,
    ) -> bool {
        for _ in 0..100 {
            if grpc_server_task.is_finished() {
                return false;
            }
            if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("The test gRPC server on port '{port}' did not start in time.");
    }

    // Starts a gRPC communication server on a free port and waits until it accepts connections.
    // Clients must not be started before the server is ready: the CLI client does not retry and
    // drops the FromServer channel on failure, which shuts down the server.
    // As the free port can be taken by another socket before the server binds it, the start is
    // retried on a new port.
    // Returns the port and the receiver on which the server forwards the received ToServer
    // messages. The returned FromServerSender must be kept alive for the whole test, otherwise
    // the server shuts down as soon as its FromServer channel is closed.
    async fn start_test_grpc_server(
        tls_config: Option<TLSConfig>,
    ) -> (
        u16,
        ToServerReceiver,
        FromServerSender,
        JoinHandle<Result<(), CommunicationMiddlewareError>>,
    ) {
        const MAX_START_ATTEMPTS: usize = 5;
        for _ in 0..MAX_START_ATTEMPTS {
            let port = get_free_port();
            let (to_grpc_server, grpc_server_receiver) = mpsc::channel::<FromServer>(20);
            let (to_server, server_receiver) = mpsc::channel::<ToServer>(20);

            let mut communications_server =
                GRPCCommunicationsServer::new(to_server, tls_config.clone());
            let socket_addr = ServerConnection::Tcp(format!("0.0.0.0:{port}").parse().unwrap());

            let grpc_server_task = tokio::spawn(async move {
                communications_server
                    .start(grpc_server_receiver, socket_addr)
                    .await
            });

            if wait_for_grpc_server(port, &grpc_server_task).await {
                return (port, server_receiver, to_grpc_server, grpc_server_task);
            }
            log::warn!(
                "Test gRPC server on port '{port}' stopped: '{:?}'. Retrying on another port.",
                grpc_server_task.await
            );
        }
        panic!("Could not start the test gRPC server after {MAX_START_ATTEMPTS} attempts.");
    }

    async fn open_agent_stream(
        port: u16,
        agent_name: &str,
    ) -> (
        mpsc::Sender<ProtoToServer>,
        tonic::Streaming<grpc::FromServer>,
    ) {
        let (tx, rx) = mpsc::channel(4);
        tx.send(ProtoToServer {
            to_server_enum: Some(ToServerEnum::AgentHello(AgentHello::new(
                agent_name,
                HashMap::new(),
            ))),
        })
        .await
        .unwrap();
        let response = AgentConnectionClient::connect(format!("http://127.0.0.1:{port}"))
            .await
            .unwrap()
            .connect_agent(ReceiverStream::new(rx))
            .await
            .unwrap()
            .into_inner();
        (tx, response)
    }

    // [itest->swdd~grpc-agent-connection-rejects-forwarding-from-replaced-stream~1]
    // [itest->swdd~grpc-agent-connection-sends-agent-gone~2]
    #[tokio::test]
    async fn itest_replaced_agent_cannot_resubscribe_and_replacement_can_disconnect() {
        let (port, mut to_server, _from_server, server) = start_test_grpc_server(None).await;
        let wait = Duration::from_secs(5);
        let name = "reconnecting_agent";
        let hello = Some(ToServer::AgentHello(commands::AgentHello {
            agent_name: name.to_owned(),
            tags: Default::default(),
        }));
        let gone = Some(ToServer::AgentGone(commands::AgentGone {
            agent_name: name.to_owned(),
        }));
        let (old_tx, mut old_response) = open_agent_stream(port, name).await;
        assert_eq!(timeout(wait, to_server.recv()).await.unwrap(), hello);
        let (new_tx, mut new_response) = open_agent_stream(port, name).await;
        assert_eq!(timeout(wait, to_server.recv()).await.unwrap(), gone);
        assert_eq!(timeout(wait, to_server.recv()).await.unwrap(), hello);

        let subscription = |id| ProtoToServer {
            to_server_enum: Some(ToServerEnum::Request(Request {
                request_id: format!("workload@{id}"),
                request_content: Some(RequestContent::CompleteStateRequest(CompleteStateRequest {
                    field_mask: vec![],
                    subscribe_for_events: true,
                })),
            })),
        };
        // The old request may already have been canceled by the transport.
        let _ = old_tx.send(subscription("old")).await;
        assert!(
            timeout(wait, old_response.message())
                .await
                .unwrap()
                .unwrap()
                .is_none()
        );
        new_tx.send(subscription("new")).await.unwrap();
        assert!(matches!(
            timeout(wait, to_server.recv()).await.unwrap(),
            Some(ToServer::Request(Request { request_id, .. }))
                if request_id == format!("{name}@workload@new")
        ));
        drop(old_tx);
        new_tx
            .send(ProtoToServer {
                to_server_enum: Some(ToServerEnum::Goodbye(Goodbye {})),
            })
            .await
            .unwrap();
        assert_eq!(timeout(wait, to_server.recv()).await.unwrap(), gone);
        assert!(
            timeout(wait, new_response.message())
                .await
                .unwrap()
                .unwrap()
                .is_none()
        );
        assert!(to_server.try_recv().is_err());
        server.abort();
    }

    // [itest->swdd~grpc-client-connection-sends-server-gone-to-agent~2]
    #[tokio::test]
    async fn itest_agent_notifies_local_manager_on_clean_eof_before_reconnecting() {
        let (port, mut to_server, from_server, server) = start_test_grpc_server(None).await;
        let name = "reconnecting_agent";
        let wait = Duration::from_secs(5);
        let (_agent_tx, agent_rx) = mpsc::channel(4);
        let (manager_tx, mut manager_rx) = mpsc::channel(4);
        let mut agent = GRPCCommunicationsClient::new_agent_communication(
            name.to_owned(),
            ServerUrl::Tcp(format!("http://127.0.0.1:{port}").parse().unwrap()),
            HashMap::new(),
            None,
        )
        .unwrap();
        let agent_task = tokio::spawn(async move { agent.run(agent_rx, manager_tx).await });
        let hello = Some(ToServer::AgentHello(commands::AgentHello {
            agent_name: name.to_owned(),
            tags: Default::default(),
        }));
        let gone = Some(ToServer::AgentGone(commands::AgentGone {
            agent_name: name.to_owned(),
        }));
        assert_eq!(timeout(wait, to_server.recv()).await.unwrap(), hello);

        let (_replacement_tx, mut replacement_response) = open_agent_stream(port, name).await;
        assert_eq!(timeout(wait, to_server.recv()).await.unwrap(), gone);
        assert_eq!(timeout(wait, to_server.recv()).await.unwrap(), hello);
        assert_eq!(
            timeout(wait, manager_rx.recv()).await.unwrap(),
            Some(FromServer::ServerGone)
        );
        assert_eq!(timeout(wait, to_server.recv()).await.unwrap(), gone);
        assert_eq!(timeout(wait, to_server.recv()).await.unwrap(), hello);
        assert!(
            timeout(wait, replacement_response.message())
                .await
                .unwrap()
                .unwrap()
                .is_none()
        );

        // A message sent over the re-established stream reaches the manager after ServerGone.
        from_server
            .server_hello(Some(name.to_owned()), vec![])
            .await
            .unwrap();
        assert!(matches!(
            timeout(wait, manager_rx.recv()).await.unwrap(),
            Some(FromServer::ServerHello(_))
        ));
        agent_task.abort();
        server.abort();
    }

    // [itest->swdd~grpc-client-connection-sends-server-gone-to-agent~2]
    #[tokio::test]
    async fn itest_agent_does_not_reconnect_when_local_manager_channel_is_closed() {
        let (port, mut to_server, _from_server, server) = start_test_grpc_server(None).await;
        let name = "agent_without_local_manager";
        let wait = Duration::from_secs(5);
        let (_agent_tx, agent_rx) = mpsc::channel(4);
        let (manager_tx, manager_rx) = mpsc::channel(4);
        let mut agent = GRPCCommunicationsClient::new_agent_communication(
            name.to_owned(),
            ServerUrl::Tcp(format!("http://127.0.0.1:{port}").parse().unwrap()),
            HashMap::new(),
            None,
        )
        .unwrap();
        let mut agent_task = tokio::spawn(async move { agent.run(agent_rx, manager_tx).await });
        let hello = Some(ToServer::AgentHello(commands::AgentHello {
            agent_name: name.to_owned(),
            tags: Default::default(),
        }));
        assert_eq!(timeout(wait, to_server.recv()).await.unwrap(), hello);
        drop(manager_rx);

        let (_replacement_tx, _replacement_response) = open_agent_stream(port, name).await;
        assert_eq!(
            timeout(wait, to_server.recv()).await.unwrap(),
            Some(ToServer::AgentGone(commands::AgentGone {
                agent_name: name.to_owned(),
            }))
        );
        assert_eq!(timeout(wait, to_server.recv()).await.unwrap(), hello);
        tokio::select! {
            result = &mut agent_task => {
                let error = result.unwrap().unwrap_err();
                assert!(error.to_string().contains("the local agent manager channel is closed"));
            }
            message = to_server.recv() => panic!("Unexpected message after disconnect: {message:?}"),
            _ = tokio::time::sleep(wait) => panic!("Agent did not exit after disconnect"),
        }
        server.abort();
    }

    // [itest->swdd~grpc-retirement-unblocks-outbound-forwarding~1]
    #[tokio::test]
    #[allow(deprecated)]
    async fn itest_command_and_legacy_cli_goodbye_unblock_log_cancellation() {
        const WAIT: Duration = Duration::from_secs(5);
        for legacy in [false, true] {
            let (port, mut to_server, from_server, server) = start_test_grpc_server(None).await;
            let (_provider_tx, mut provider) = open_agent_stream(port, "log_provider").await;
            assert!(matches!(
                timeout(WAIT, to_server.recv()).await.unwrap(),
                Some(ToServer::AgentHello(_))
            ));

            let channel = Endpoint::from_shared(format!("http://127.0.0.1:{port}"))
                .unwrap()
                .initial_stream_window_size(1024)
                .connect()
                .await
                .unwrap();
            let (tx, rx) = mpsc::channel(4);
            tx.send(ProtoToServer {
                to_server_enum: Some(ToServerEnum::CommanderHello(CommanderHello::new())),
            })
            .await
            .unwrap();
            let _unread_response = if legacy {
                CliConnectionClient::new(channel)
                    .connect_cli(ReceiverStream::new(rx))
                    .await
                    .unwrap()
            } else {
                CommandConnectionClient::new(channel)
                    .connect_command(ReceiverStream::new(rx))
                    .await
                    .unwrap()
            };
            tx.send(ProtoToServer {
                to_server_enum: Some(ToServerEnum::Request(Request {
                    request_id: "campaign".to_owned(),
                    request_content: Some(RequestContent::CompleteStateRequest(
                        CompleteStateRequest {
                            field_mask: vec![],
                            subscribe_for_events: true,
                        },
                    )),
                })),
            })
            .await
            .unwrap();
            let Some(ToServer::Request(Request { request_id, .. })) =
                timeout(WAIT, to_server.recv()).await.unwrap()
            else {
                panic!("command request was not forwarded");
            };

            let payload = "x".repeat(256 * 1024);
            let mut stalled = false;
            for _ in 0..100 {
                match timeout(
                    Duration::from_millis(250),
                    from_server.error(request_id.clone(), payload.clone()),
                )
                .await
                {
                    Ok(result) => result.unwrap(),
                    Err(_) => {
                        stalled = true;
                        break;
                    }
                }
            }
            assert!(stalled, "outbound queue did not fill (legacy={legacy})");

            tx.send(ProtoToServer {
                to_server_enum: Some(ToServerEnum::Goodbye(Goodbye {})),
            })
            .await
            .unwrap();
            assert!(matches!(
                timeout(WAIT, to_server.recv()).await.unwrap(),
                Some(ToServer::CommanderGone(gone))
                    if request_id.split_once('@').unwrap().0 == gone.connection_name
            ));
            timeout(WAIT, from_server.logs_cancel_request(request_id.clone()))
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(
                timeout(WAIT, provider.message()).await.unwrap().unwrap().unwrap().from_server_enum,
                Some(FromServerEnum::LogsCancelRequest(cancel)) if cancel.request_id == request_id
            ));
            server.abort();
        }
    }

    async fn generate_test_grpc_communication_client(
        server_addr: &str,
        comm_type: &CommunicationType,
        test_request_id: &str,
        to_grpc_server: FromServerSender,
        tls_config: Option<security::TLSConfig>,
    ) -> (
        ToServerSender,
        JoinHandle<Result<(), CommunicationMiddlewareError>>,
    ) {
        let (to_grpc_client, grpc_client_receiver) = mpsc::channel::<ToServer>(20);
        let url = ServerUrl::Tcp(format!("https://{server_addr}"));
        let grpc_communications_client = match comm_type {
            CommunicationType::Cli => GRPCCommunicationsClient::new_cli_communication(
                test_request_id.to_owned(),
                url,
                tls_config,
            ),
            CommunicationType::Agent => GRPCCommunicationsClient::new_agent_communication(
                test_request_id.to_owned(),
                url,
                HashMap::new(),
                tls_config,
            ),
        };

        let grpc_client_task = tokio::spawn(async move {
            grpc_communications_client?
                .run(grpc_client_receiver, to_grpc_server)
                .await
        });

        (to_grpc_client, grpc_client_task)
    }

    async fn generate_test_grpc_communication_setup(
        comm_type: CommunicationType,
        test_request_id: &str,
        tls_pem_files_package: Option<&TestPEMFilesPackage>,
    ) -> (
        ToServerSender,                                       // to_grpc_client
        ToServerReceiver,                                     // server_receiver
        JoinHandle<Result<(), CommunicationMiddlewareError>>, // grpc_server_task
        JoinHandle<Result<(), CommunicationMiddlewareError>>, // grpc_client_task
    ) {
        ///////////////////////////////////////////////////////////////////////////////////////////////////////////////////////////////////
        //                                         _____________                                _________________
        //                                        |             | -----grpc over http(s)-----> |    0.0.0.0:port |
        //  test_case ------->to_grpc_client----->| grpc_client |                              |    grpc_server  |
        //                                        |_____________|                              |_________________|
        //                                                                                              |---to_server---> server_receiver
        //
        //////////////////////////////////////////////////////////////////////////////////////////////////////////////////////////////////

        let (server_tls_config, agent_tls_config, cli_tls_config) =
            if let Some(tls_pem_files_package) = tls_pem_files_package {
                (
                    Some(tls_pem_files_package.get_server_tls_config()),
                    Some(tls_pem_files_package.get_agent_tls_config()),
                    Some(tls_pem_files_package.get_cli_tls_config()),
                )
            } else {
                (None, None, None)
            };

        // create communication server
        let (port, server_receiver, to_grpc_server, grpc_server_task) =
            start_test_grpc_server(server_tls_config).await;
        let server_addr = format!("0.0.0.0:{port}");

        // create communication client
        let (to_grpc_client, grpc_client_task) = generate_test_grpc_communication_client(
            &server_addr,
            &comm_type,
            test_request_id,
            to_grpc_server,
            match comm_type {
                CommunicationType::Agent => agent_tls_config,
                CommunicationType::Cli => cli_tls_config,
            },
        )
        .await;

        (
            to_grpc_client,
            server_receiver,
            grpc_server_task,
            grpc_client_task,
        )
    }

    // [itest->swdd~grpc-server-activate-mtls-when-certificates-and-key-provided-upon-start~1]
    // [itest->swdd~grpc-cli-activate-mtls-when-certificates-and-key-provided-upon-start~1]
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)] // set worker_threads = 1 to solve the failing of the test on woodpecker
    async fn itest_grpc_communication_client_cli_connection_grpc_server_received_request_complete_state_with_tls()
     {
        let _ = env_logger::builder().is_test(true).try_init();
        let test_request_id = "test_request_id";
        let test_pem_files_package = TestPEMFilesPackage::new().unwrap();

        let (to_grpc_client, mut server_receiver, _grpc_server_task, _grpc_client_task) =
            generate_test_grpc_communication_setup(
                CommunicationType::Cli,
                test_request_id,
                Some(&test_pem_files_package),
            )
            .await;

        // send request to grpc client
        let request_complete_state_result = to_grpc_client
            .request_complete_state(
                test_request_id.to_owned(),
                CompleteStateRequest {
                    field_mask: vec![],
                    subscribe_for_events: false,
                },
            )
            .await;

        assert!(request_complete_state_result.is_ok());

        // read request forwarded by grpc communication server
        let result = timeout(Duration::from_secs(10), server_receiver.recv()).await;

        assert!(matches!(
            result,
            Ok(Some(ToServer::Request(
                Request{
                    request_id,
                    request_content: Some(RequestContent::CompleteStateRequest(CompleteStateRequest {
                        field_mask,
                        subscribe_for_events
                    }))
                }
            ))) if request_id.contains(test_request_id) && field_mask.is_empty() && !subscribe_for_events
        ));
    }

    // [itest->swdd~grpc-server-provides-endpoint-for-cli-connection-handling~1]
    // [itest->swdd~grpc-server-creates-cli-connection~1]
    // [itest->swdd~grpc-server-deactivate-mtls-when-no-certificates-and-no-key-provided-upon-start~1]
    // [itest->swdd~grpc-cli-deactivate-mtls-when-no-certificates-and-no-key-provided-upon-start~1]
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)] // set worker_threads = 1 to solve the failing of the test on woodpecker
    async fn itest_grpc_communication_client_cli_connection_grpc_server_received_request_complete_state()
     {
        let test_request_id = "test_request_id";
        let (to_grpc_client, mut server_receiver, _, _) =
            generate_test_grpc_communication_setup(CommunicationType::Cli, test_request_id, None)
                .await;

        // send request to grpc client
        let request_complete_state_result = to_grpc_client
            .request_complete_state(
                test_request_id.to_owned(),
                CompleteStateRequest {
                    field_mask: vec![],
                    subscribe_for_events: false,
                },
            )
            .await;

        assert!(request_complete_state_result.is_ok());

        // read request forwarded by grpc communication server
        let result = timeout(Duration::from_millis(3000), server_receiver.recv()).await;

        assert!(matches!(
            result,
            Ok(Some(ToServer::Request(
                Request{
                    request_id,
                    request_content: Some(RequestContent::CompleteStateRequest(CompleteStateRequest {
                        field_mask,
                        subscribe_for_events
                    }))
                }
            ))) if request_id.contains(test_request_id) && field_mask.is_empty() && !subscribe_for_events
        ));
    }

    // [itest->swdd~grpc-server-provides-endpoint-for-cli-connection-handling~1]
    // [itest->swdd~grpc-server-creates-cli-connection~1]
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)] // set worker_threads = 1 to solve the failing of the test on woodpecker
    async fn itest_grpc_communication_client_cli_connection_grpc_server_received_update_state() {
        let test_request_id = "test_request_id";
        let (to_grpc_client, mut server_receiver, _, _) =
            generate_test_grpc_communication_setup(CommunicationType::Cli, test_request_id, None)
                .await;

        // send request to grpc client
        let update_state_result = to_grpc_client
            .update_state(
                test_request_id.to_owned(),
                CompleteState {
                    ..Default::default()
                },
                vec![],
            )
            .await;
        assert!(update_state_result.is_ok());

        // read request forwarded by grpc communication server
        let result = timeout(Duration::from_millis(3000), server_receiver.recv()).await;

        assert!(matches!(
            result,
            Ok(Some(ToServer::Request(Request{request_id, request_content: _}))
            ) if request_id.contains(test_request_id)
        ));
    }

    // [itest->swdd~grpc-agent-deactivate-mtls-when-no-certificates-and-no-key-provided-upon-start~1]
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)] // set worker_threads = 1 to solve the failing of the test on woodpecker
    async fn itest_grpc_communication_client_agent_connection_grpc_server_received_agent_hello() {
        let test_agent_name = "test_agent_name";
        let (_, mut server_receiver, _, _) =
            generate_test_grpc_communication_setup(CommunicationType::Agent, test_agent_name, None)
                .await;

        let result = timeout(Duration::from_secs(10), server_receiver.recv()).await;

        assert_eq!(
            result,
            Ok(Some(ToServer::AgentHello(commands::AgentHello {
                agent_name: test_agent_name.to_owned(),
                tags: Default::default(),
            })))
        );
    }

    // [itest->swdd~grpc-agent-activate-mtls-when-certificates-and-key-provided-upon-start~1]
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)] // set worker_threads = 1 to solve the failing of the test on woodpecker
    async fn itest_grpc_communication_client_agent_connection_grpc_server_received_agent_hello_with_tls()
     {
        let _ = env_logger::builder().is_test(true).try_init();
        let test_agent_name = "test_agent_name";
        let test_pem_files_package = TestPEMFilesPackage::new().unwrap();

        let (_, mut server_receiver, _, _) = generate_test_grpc_communication_setup(
            CommunicationType::Agent,
            test_agent_name,
            Some(&test_pem_files_package),
        )
        .await;

        let result = timeout(Duration::from_secs(10), server_receiver.recv()).await;

        assert_eq!(
            result,
            Ok(Some(ToServer::AgentHello(commands::AgentHello {
                agent_name: test_agent_name.to_owned(),
                tags: Default::default(),
            })))
        );
    }

    // [itest->swdd~grpc-client-supports-tcp-and-unix-domain-socket-endpoints~1]
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn itest_grpc_communication_client_agent_connection_over_unix_domain_socket() {
        let test_agent_name = "test_agent_name";
        let tempdir = TempDir::new().unwrap();
        let socket_path = tempdir.path().join("ankaios.sock");

        let (to_grpc_server, grpc_server_receiver) = mpsc::channel::<FromServer>(20);
        let (to_server, mut server_receiver) = mpsc::channel::<ToServer>(20);

        let mut communications_server = GRPCCommunicationsServer::new(to_server, None);
        let socket_endpoint = ServerConnection::Unix(socket_path.clone());
        let _grpc_server_task = tokio::spawn(async move {
            communications_server
                .start(grpc_server_receiver, socket_endpoint)
                .await
        });

        let (_, grpc_client_receiver) = mpsc::channel::<ToServer>(20);
        let url = ServerUrl::Unix(socket_path);
        let grpc_communications_client = GRPCCommunicationsClient::new_agent_communication(
            test_agent_name.to_owned(),
            url,
            HashMap::new(),
            None,
        );
        let _grpc_client_task = tokio::spawn(async move {
            grpc_communications_client?
                .run(grpc_client_receiver, to_grpc_server)
                .await
        });

        let result = timeout(Duration::from_secs(10), server_receiver.recv()).await;

        assert_eq!(
            result,
            Ok(Some(ToServer::AgentHello(commands::AgentHello {
                agent_name: test_agent_name.to_owned(),
                tags: Default::default(),
            })))
        );
    }

    // Connects a raw CommandConnectionClient to the test server, retrying until the
    // server accepts connections.
    async fn connect_command_client_with_retry(url: String) -> CommandConnectionClient<Channel> {
        for _ in 0..50 {
            if let Ok(client) = CommandConnectionClient::connect(url.clone()).await {
                return client;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("Could not connect to the test gRPC server on '{url}'.");
    }

    // [itest->swdd~grpc-commander-connection-creates-from-server-channel~1]
    // [itest->swdd~grpc-commander-connection-checks-version-compatibility~1]
    // [itest->swdd~grpc-commander-connection-stores-from-server-channel-tx~1]
    // [itest->swdd~grpc-commander-connection-forwards-commands-to-server~1]
    // [itest->swdd~grpc-commander-connection-responds-with-from-server-channel-rx~1]
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)] // set worker_threads = 1 to solve the failing of the test on woodpecker
    async fn itest_grpc_communication_command_connection_grpc_server_received_request_complete_state()
     {
        let test_request_id = "test_request_id";
        let (port, mut server_receiver, _to_grpc_server, _grpc_server_task) =
            start_test_grpc_server(None).await;

        let (client_to_server_tx, grpc_client_receiver) = mpsc::channel::<ProtoToServer>(20);

        // The first message on the stream must be the CommanderHello.
        client_to_server_tx
            .send(ProtoToServer {
                to_server_enum: Some(ToServerEnum::CommanderHello(CommanderHello::new())),
            })
            .await
            .unwrap();

        let mut client =
            connect_command_client_with_retry(format!("http://127.0.0.1:{port}")).await;
        let _response_stream = client
            .connect_command(ReceiverStream::new(grpc_client_receiver))
            .await
            .unwrap()
            .into_inner();

        // Send a request through the established commander connection.
        client_to_server_tx
            .send(ProtoToServer {
                to_server_enum: Some(ToServerEnum::Request(Request {
                    request_id: test_request_id.to_owned(),
                    request_content: Some(RequestContent::CompleteStateRequest(
                        CompleteStateRequest {
                            field_mask: vec![],
                            subscribe_for_events: false,
                        },
                    )),
                })),
            })
            .await
            .unwrap();

        let result = timeout(Duration::from_secs(10), server_receiver.recv()).await;

        assert!(matches!(
            result,
            Ok(Some(ToServer::Request(Request {
                request_id,
                request_content: Some(RequestContent::CompleteStateRequest(CompleteStateRequest {
                    field_mask,
                    subscribe_for_events,
                })),
            }))) if request_id.contains(test_request_id) && field_mask.is_empty() && !subscribe_for_events
        ));
    }

    // [itest->swdd~grpc-commander-connection-checks-version-compatibility~1]
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)] // set worker_threads = 1 to solve the failing of the test on woodpecker
    async fn itest_grpc_communication_command_connection_refused_on_version_mismatch() {
        let (port, _server_receiver, _to_grpc_server, _grpc_server_task) =
            start_test_grpc_server(None).await;

        let (client_to_server_tx, grpc_client_receiver) = mpsc::channel::<ProtoToServer>(20);

        // Send a CommanderHello with an incompatible protocol version.
        client_to_server_tx
            .send(ProtoToServer {
                to_server_enum: Some(ToServerEnum::CommanderHello(CommanderHello {
                    protocol_version: "0.0.1".to_owned(),
                })),
            })
            .await
            .unwrap();

        let mut client =
            connect_command_client_with_retry(format!("http://127.0.0.1:{port}")).await;
        let result = client
            .connect_command(ReceiverStream::new(grpc_client_receiver))
            .await;

        assert_eq!(result.unwrap_err().code(), tonic::Code::FailedPrecondition);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)] // set worker_threads = 1 to solve the failing of the test on woodpecker
    async fn itest_grpc_communication_command_connection_refused_on_missing_commander_hello() {
        let (port, _server_receiver, _to_grpc_server, _grpc_server_task) =
            start_test_grpc_server(None).await;

        let (client_to_server_tx, grpc_client_receiver) = mpsc::channel::<ProtoToServer>(20);

        // Send a message that is not a CommanderHello as the first message.
        client_to_server_tx
            .send(ProtoToServer {
                to_server_enum: Some(ToServerEnum::Goodbye(Goodbye {})),
            })
            .await
            .unwrap();

        let mut client =
            connect_command_client_with_retry(format!("http://127.0.0.1:{port}")).await;
        let result = client
            .connect_command(ReceiverStream::new(grpc_client_receiver))
            .await;

        assert_eq!(result.unwrap_err().code(), tonic::Code::InvalidArgument);
    }

    async fn connect_command_client_with_retry_unix_socket(
        socket_path: PathBuf,
    ) -> CommandConnectionClient<Channel> {
        for _ in 0..50 {
            let path = socket_path.clone();
            let connect_result = Endpoint::try_from("http://[::]:50061")
                .unwrap()
                .connect_with_connector(service_fn(move |_| {
                    let path = path.clone();
                    async move { UnixStream::connect(path).await.map(TokioIo::new) }
                }))
                .await;

            if let Ok(channel) = connect_result {
                return CommandConnectionClient::new(channel);
            }

            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        panic!(
            "Could not connect to the test gRPC unix socket server on '{}'.",
            socket_path.display()
        );
    }

    // [itest->swdd~grpc-server-supports-tcp-and-unix-domain-socket-endpoints~1]
    // [itest->swdd~server-supports-tcp-and-unix-domain-socket-endpoints~1]
    // [itest->swdd~server-restricts-unix-domain-socket-permissions~1]
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn itest_grpc_communication_command_connection_over_unix_domain_socket() {
        let test_request_id = "test_request_id";
        let tempdir = TempDir::new().unwrap();
        let socket_path = tempdir.path().join("ankaios.sock");

        let (to_grpc_server, grpc_server_receiver) = mpsc::channel::<FromServer>(20);
        let (to_server, mut server_receiver) = mpsc::channel::<ToServer>(20);

        let mut communications_server = GRPCCommunicationsServer::new(to_server, None);

        let socket_endpoint = ServerConnection::Unix(socket_path.clone());
        let _grpc_server_task = tokio::spawn(async move {
            communications_server
                .start(grpc_server_receiver, socket_endpoint)
                .await
        });

        let (client_to_server_tx, grpc_client_receiver) = mpsc::channel::<ProtoToServer>(20);

        client_to_server_tx
            .send(ProtoToServer {
                to_server_enum: Some(ToServerEnum::CommanderHello(CommanderHello::new())),
            })
            .await
            .unwrap();

        let mut client = connect_command_client_with_retry_unix_socket(socket_path.clone()).await;

        let socket_permissions = std::fs::metadata(&socket_path).unwrap().permissions();
        assert_eq!(socket_permissions.mode() & 0o777, 0o660);

        let _response_stream = client
            .connect_command(ReceiverStream::new(grpc_client_receiver))
            .await
            .unwrap()
            .into_inner();

        client_to_server_tx
            .send(ProtoToServer {
                to_server_enum: Some(ToServerEnum::Request(Request {
                    request_id: test_request_id.to_owned(),
                    request_content: Some(RequestContent::CompleteStateRequest(
                        CompleteStateRequest {
                            field_mask: vec![],
                            subscribe_for_events: false,
                        },
                    )),
                })),
            })
            .await
            .unwrap();

        let result = timeout(Duration::from_secs(10), server_receiver.recv()).await;

        drop(to_grpc_server);

        assert!(matches!(
            result,
            Ok(Some(ToServer::Request(Request {
                request_id,
                request_content: Some(RequestContent::CompleteStateRequest(CompleteStateRequest {
                    field_mask,
                    subscribe_for_events,
                })),
            }))) if request_id.contains(test_request_id) && field_mask.is_empty() && !subscribe_for_events
        ));
    }
}
