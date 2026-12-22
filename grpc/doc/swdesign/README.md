# gRPC Communication Middleware - SW Design

## About this document

This document describes the Software Design for the gRPC Communication Middleware.

## Context View

![Context](drawio/context_view.drawio.svg)

The gRPC Communication Middleware is a specific implementation of the Ankaios Communication Middleware. It is responsible for handling the communication between an instance of the Ankaios Server and the Agents connected to it including the initial connection of an Agent.

The Ankaios Communication Middleware is specified by two interfaces defined by the Common Library. The gRPC Communication Middleware implements these interfaces.

The Communication Middleware interfaces define how the middleware is started and how data flows in and out of it. To be able to have an easily exchangeable middleware and at the same time reduce the amount of code, the data flow is going through the Communication Channels also defined by the Common library.

Furthermore, the gRPC Communication Middleware supports mutual Transport Layer Security (mTLS), providing an additional layer of security for any gRPC communication between the Ankaios Server and its connected Agents. This feature ensures that both the server and the agent are authenticated before establishing a secure connection, thereby protecting sensitive data from potential eavesdropping or tampering.

To enable mTLS, the gRPC Communication Middleware leverages client and server certificates, which are managed within the Common Library. When an Agent attempts to connect to the Ankaios Server, it presents its certificate for verification. Similarly, the server presents its own certificate to the connecting Agent. If both certificates are valid and trusted, the connection is established securely using mTLS.

By implementing this security measure, the gRPC Communication Middleware ensures that only authorized Agents can connect to the Ankaios Server, thereby enhancing the overall system's resilience against unauthorized access.

## Constraints, risks and decisions

No Constraints or risks are known at the time of writing this document.

### Design decisions

The following section holds the design decisions taken during the development of the gRPC Communication Middleware.

#### Delegate gRPC workflows to the tonic external library
`swdd~grpc-delegate-workflow-to-external-library~1`

Status: approved

Ankaios uses the tonic crate to handle gRPC communication and automatic protobuf code generation.

Rationale:

The tonic crate provides all functionality needed to handle the gRPC communication and thus reduces the implementation and integration effort.

Needs:
- impl

Assumptions:

No assumptions were taken.

Considered alternatives:

* implementing the gRPC protocol completely inside the middleware
* using an http library and a protobuf converter

#### Commander applications use a dedicated server endpoint
`swdd~grpc-commander-uses-dedicated-server-endpoint~1`

Status: approved

Commander applications (the Ankaios CLI `ank` and third-party command components) shall connect to the Ankaios server through a dedicated `CommandConnection` gRPC endpoint that is separate from the agent endpoint.

Comment:
The `CommandConnection` endpoint stores its clients in a separate senders map, so that messages targeted at agents (e.g. unsolicited `UpdateWorkloadState` and `LogsCancelRequest` messages) are never delivered to commander applications.
The existing `CliConnection` endpoint remains unchanged for backwards compatibility.

Rationale:
Third party command applications should not receive unsolicited `UpdateWorkloadState` and `LogsCancelRequest` messages which agents normally do.
A new dedicated endpoint cleanly separates the two client kinds at the interface level instead of patching the behavior of a shared connection.
Leaving the old endpoint as is also provides backwards compatibility for older clients.

Needs:
- impl

Assumptions:
No assumptions were taken.

Considered alternatives:

* Adding an optional attribute to the `CommanderHello` message to opt out of the unsolicited `UpdateWorkloadState` messages.
  This was rejected because it would leave the interface in a strange state where the connection can be configured to still send unnecessary `UpdateWorkloadState` messages.
  Such an attribute would be a patch to the external interface rather than a real fix of the underlying problem.

## Structural view

![Unit overview](drawio/unit_overview.drawio.svg)

### gRPC Client

The gRPC Client handles two types of communication. The first type is for the Ankaios Agent. The second one is for the Ankaios CLI.
Upon startup, the gRPC Client establishes the connection to the server. In case of the Ankaios Agent type of communication the server sends the "Agent Hello".
Where in case of the Ankaios CLI type of communication the server does not send the "Agent Hello".
Once the connection is there, it forwards messages from and to the Ankaios Agent or to the Ankaios CLI depending on the connection type.

### gRPC Server

The gRPC Server handles the communication for the Ankaios Server.
It spawns a green thread that accepts connections from Ankaios Agents and creates a gRPC Agent Connection for each Agent.
The gRPC Server also forwards messages from the Ankaios Server to the Agents.

### Agent Senders Map

The Agent Senders Map holds the sink ends of the channels to the Ankaios Agents.
It also allows concurrent access to the sinks by internal locking.

### Commander Senders Map

The Commander Senders Map holds the sink ends of the channels to the connected commander applications (i.e. the ank cli and third-party command components).
It uses the same type as the Agent Senders Map and allows concurrent access to the sinks by internal locking.
Keeping the commander sinks separate from the agent sinks ensures that agent-targeted messages (e.g. workload updates, workload states) are never delivered to commander applications.

### FromServer Proxy

The FromServer Proxy provides functions that forward FromServer messages to and from Ankaios via gRPC.
The Proxy functions also do conversion of the transferred objects to the appropriate format.

### ToServer Proxy

The ToServer Proxy provides functions that forward ToServer messages to and from Ankaios via gRPC.
The Proxy functions also do conversion of the transferred objects to the appropriate format.

### gRPC Agent Connection

One gRPC Agent Connection is created by the gRPC Server at startup. The gRPC Server then spawns a tonic gRPC service in a new green thread and all calls to the service are handled in tasks by the gRPC Agent Connection.

### gRPC Commander Connection

One gRPC Commander Connection is created by the gRPC Server at startup. This connection is used by the Ankaios CLI `ank` or by third-party-applications to connect to the Ankaios server. The gRPC Server then spawns a tonic gRPC service in a new green thread and all calls to the service are handled in tasks by the gRPC Commander Connection.

### gRPC CLI Connection (deprecated)

Deprecated: use the gRPC Commander Connection instead.

One gRPC CLI Connection is created by the gRPC Server at startup and is kept only for backwards compatibility. Its clients are stored in the same Agent Senders Map as the Ankaios Agents and therefore receive messages targeted at agents (e.g. unsolicited workload states). New commander applications shall connect via the gRPC Commander Connection.

## Behavioral view

### Startup

The following diagram shows the startup sequence of the gRPC Server and Client:

![Startup](plantuml/seq_startup.svg)

#### gRPC Server creates gRPC Agent Connection
`swdd~grpc-server-creates-agent-connection~1`

Status: approved

Upon startup, the gRPC Server shall create a gRPC Agent Connection responsible for handling calls from the gRPC Client

Tags:
- gRPC_Agent_Connection

Needs:
- impl
- itest

#### gRPC Server creates gRPC CLI Connection
`swdd~grpc-server-creates-cli-connection~1`

Status: approved

Upon startup, the gRPC Server shall create a gRPC CLI Connection responsible for handling calls from the gRPC Client

Comment:
Deprecated: this connection is kept only for backwards compatibility. New commander applications shall use the gRPC Commander Connection (`swdd~grpc-server-creates-commander-connection~1`) instead.

Tags:
- gRPC_Commander_Connection

Needs:
- impl
- itest

#### gRPC Server creates gRPC Commander Connection
`swdd~grpc-server-creates-commander-connection~1`

Status: approved

Upon startup, the gRPC Server shall create a gRPC Commander Connection responsible for handling calls from the `ank` cli commander applications.

Rationale:
Commander applications shall be handled independently of the Ankaios agents so that agent-targeted messages are never delivered to commander applications.

Tags:
- gRPC_Commander_Connection

Needs:
- impl

#### gRPC Server spawns tonic service
`swdd~grpc-server-spawns-tonic-service~1`

Status: approved

After the gRPC Agent Connection is created, the gRPC Server shall spawn a tonic gRPC service in a new green thread.

Comment:
Each call to the spawned gRPC service is started in a new task inside the green thread and is handled by the gRPCAgentConnection

Tags:
- gRPC_Server

Needs:
- impl
- itest

#### gRPC Server supports TCP and unix domain socket endpoints
`swdd~grpc-server-supports-tcp-and-unix-domain-socket-endpoints~1`

Status: approved

The gRPC Server shall support listening for incoming gRPC connections on either a TCP socket endpoint or a Unix domain socket endpoint.

Rationale:
Unix domain sockets allow securing local communication using IAM improving the ease of use.

Tags:
- gRPC_Server

Needs:
- impl
- utest
- itest

#### gRPC Server sets unix domain socket group ownership
`swdd~grpc-server-sets-unix-domain-socket-group-ownership~1`

Status: approved

When the gRPC Server creates a Unix domain socket endpoint and a socket group is configured, the gRPC Server shall set the group ownership of the socket file to that group.

Rationale:
Group ownership of the socket file allows controlling local access to the Unix domain socket through group permissions.

Tags:
- gRPC_Server

Needs:
- impl
- utest

#### gRPC Server restricts unix domain socket file permissions
`swdd~grpc-server-restricts-unix-domain-socket-permissions~1`

Status: approved

When the gRPC Server creates a Unix domain socket endpoint, the gRPC Server shall restrict the permissions of the socket file to `0660`.

Rationale:
Restricting the socket file permissions to owner and group read/write access prevents other local users from connecting to the Unix domain socket.

Tags:
- gRPC_Server

Needs:
- impl
- utest

#### gRPC Server provides a gRPC endpoint for CLI connection handling
`swdd~grpc-server-provides-endpoint-for-cli-connection-handling~1`

Status: approved

The gRPC Server shall provide a gRPC endpoint for handling the gRPC CLI connection.

Comment:
Deprecated: this endpoint is kept only for backwards compatibility. New commander applications shall use the gRPC Commander Connection endpoint (`swdd~grpc-server-provides-endpoint-for-commander-connection-handling~1`) instead.

Tags:
- gRPC_Server

Needs:
- impl
- itest

#### gRPC Server provides a gRPC endpoint for commander connection handling
`swdd~grpc-server-provides-endpoint-for-commander-connection-handling~1`

Status: approved

The gRPC Server shall provide a gRPC endpoint for handling the gRPC Commander connection.

Tags:
- gRPC_Server

Needs:
- impl

#### gRPC Client retries gRPC Agent Connection to server upon connection loss
`swdd~grpc-client-retries-connection~2`

Status: approved

The gRPC Client shall retry the gRPC Agent Connection to gRPC Server upon connection loss with a timeout of 1 second.

Comment:
The reconnect sequence applies only if the local agent manager can be notified of the connection loss.

Tags:
- gRPC_Client

Needs:
- impl
- itest

#### gRPC Client never retries gRPC CLI Connection to server upon connection errors
`swdd~grpc-client-never-retries-cli-connection~1`

Status: approved

The gRPC Client shall not retry the gRPC CLI Connection to gRPC Server upon any connection errors.

Tags:
- gRPC_Client

Needs:
- impl
- itest

#### gRPC Client outputs error on server unavailability for gRPC CLI Connection
`swdd~grpc-client-outputs-error-server-unavailability-for-cli-connection~1`

Status: approved

The gRPC Client shall output error message if the gRPC Server is not available while establishing the gRPC CLI Connection.

Tags:
- gRPC_Client

Needs:
- impl
- itest

#### gRPC Client outputs error on server connection loss for gRPC CLI Connection
`swdd~grpc-client-outputs-error-server-connection-loss-for-cli-connection~1`

Status: approved

The gRPC Client shall output error message when losing gRPC CLI Connection to the gRPC Server.

Tags:
- gRPC_Client

Needs:
- impl
- itest

#### gRPC Client creates to server channel
`swdd~grpc-client-creates-to-server-channel~1`

Status: approved

Before connecting to the gRPC Server, the gRPC Client shall create a ToServer Channel for sending commands to the gRPC Server.

Tags:
- gRPC_Client

Needs:
- impl
- itest

#### gRPC Client supports TCP and unix domain socket endpoints
`swdd~grpc-client-supports-tcp-and-unix-domain-socket-endpoints~1`

Status: approved

The gRPC Client shall support connecting to the gRPC Server via either a TCP socket endpoint or a Unix domain socket endpoint.

Rationale:
Unix domain sockets allow securing local communication using IAM improving the ease of use.

Tags:
- gRPC_Client

Needs:
- impl
- itest

#### gRPC Client connects with agent hello
`swdd~grpc-client-connects-with-agent-hello~1`

Status: approved

The gRPC Client shall connect with the gRPC Server by sending `AgentHello` and the receiving side of the ToServer Channel.

Tags:
- gRPC_Client

Needs:
- impl
- itest

#### gRPC Client connects with unique name for gRPC CLI Connection
`swdd~grpc-client-connects-with-unique-cli-connection-name~1`

Status: approved

The gRPC Client shall establish a gRPC CLI Connection to the gRPC Server by using a unique name.

Tags:
- gRPC_Client

Needs:
- impl
- itest

#### gRPC Commander Connection connects with a unique name
`swdd~grpc-client-connects-with-unique-commander-connection-name~1`

Status: approved

For each received connection request, the gRPC Commander Connection shall assign a unique name to the commander application.

Rationale:
The unique name is used as request id prefix to route the responses back to the correct commander application.

Tags:
- gRPC_Commander_Connection

Needs:
- impl

#### gRPC Client send supported version with first message
`swdd~grpc-client-sends-supported-version~1`

Status: approved

The gRPC Client shall send the Ankaios version it was built with in the first message to the gRPC Server.

Comment:
The gRPC Client shall also handle the case where the connection is closed due to a version mismatch error.

Tags:
- gRPC_Client

Needs:
- impl
- itest

#### gRPC Agent Connection creates from server channel
`swdd~grpc-agent-connection-creates-from-server-channel~1`

Status: approved

For each received connection request, the gRPC Agent Connection shall create a new FromServer Channel for this agent.

Tags:
- gRPC_Agent_Connection

Needs:
- impl
- itest

#### gRPC Agent Connection checks incoming connection version for compatibility
`swdd~grpc-agent-connection-checks-version-compatibility~1`

Status: approved

For each received connection request, the gRPC Agent Connection shall:
* check the received version for compatibility
* refuse the connection if the version is not provided or is not supported.

Tags:
- gRPC_Agent_Connection

Needs:
- impl
- itest

#### gRPC Agent Connection stores from server channel tx
`swdd~grpc-agent-connection-stores-from-server-channel-tx~1`

Status: approved

For each received connection request, the gRPC Agent Connection shall store the created FromServer Channel in the Agent Senders Map.

Tags:
- gRPC_Agent_Connection

Needs:
- impl
- itest

#### gRPC Agent Connection responds to client with from server channel rx
`swdd~grpc-agent-connection-responds-with-from-server-channel-rx~1`

Status: approved

The gRPC Agent Connection shall respond to the connection request of the gRPC Client with the receiving side of an FromServer Channel.

Tags:
- gRPCAgentConnection

Needs:
- impl
- itest

#### gRPC Agent Connection forwards AgentHello to Ankaios Server
`swdd~grpc-agent-connection-forwards-hello-to-ankaios-server~1`

Status: approved

The gRPC Agent Connection shall forward the AgentHello message to the Ankaios Server.

Rationale:
The Ankaios Server needs to know when a new Agent is connected in order to send it the Current State and the current Workload States needed for the dependency management.

Tags:
- gRPC_Agent_Connection

Needs:
- impl
- itest

#### gRPC Commander Connection creates from server channel
`swdd~grpc-commander-connection-creates-from-server-channel~1`

Status: approved

For each received connection request, the gRPC Commander Connection shall create a new FromServer Channel for this agent.

Tags:
- gRPC_Commander_Connection

Needs:
- impl
- itest

#### gRPC Commander Connection checks incoming connection version for compatibility
`swdd~grpc-commander-connection-checks-version-compatibility~1`

Status: approved

For each received connection request, the gRPC Commander Connection shall:
* check the received version for compatibility
* refuse the connection if the version is not provided or is not supported.

Tags:
- gRPC_Commander_Connection

Needs:
- impl
- itest

#### gRPC Commander Connection stores from server channel sender
`swdd~grpc-commander-connection-stores-from-server-channel-tx~1`

Status: approved

For each received connection request, the gRPC Commander Connection shall store the created FromServer Channel in the Commander Senders Map.

Tags:
- gRPC_Commander_Connection

Needs:
- impl
- itest

#### gRPC Commander Connection responds to client with from server channel receiver
`swdd~grpc-commander-connection-responds-with-from-server-channel-rx~1`

Status: approved

The gRPC Commander Connection shall respond to the connection request of the gRPC Client with the receiving side of an FromServer Channel.

Tags:
- gRPC_Commander_Connection

Needs:
- impl
- itest

#### gRPC Server forwards responses to commander applications
`swdd~grpc-server-forwards-responses-to-commander~1`

Status: approved

When the gRPC Server receives a Response whose request id prefix does not match any entry in the Agent Senders Map, the gRPC Server shall forward the Response to the matching entry in the Commander Senders Map.

Rationale:
Responses to commands issued by commander applications must be routed back to the requesting commander application, which is stored in the Commander Senders Map.

Tags:
- FromServerProxy

Needs:
- impl
- utest

### Secure mTLS and insecure communication

This chapter describes how secure and insecure communication is handled by the gRPC library.

#### Support PEM file format for X509 certificates
`swdd~grpc-supports-pem-file-format-for-X509-certificates~1`

Status: approved

When a PEM file is provided as certificate, the gRPC middleware shall:
* parse the given PEM file into x509 certificate buffer format.
* use the parsed x509 certificate to setup the TLS configuration.

Rationale:

The advantage of using a PEM file is due to its text-based, human-readable format, making it more versatile, as it can contain certificates, private keys, public keys and even certificate chain, compared to DER.

Needs:
- impl
- utest

#### Support PEM file format for keys
`swdd~grpc-supports-pem-file-format-for-keys~1`

Status: approved

When a PEM file is provided as a key, the gRPC middleware shall:
* parse the given PEM file into a buffer containing the key.
* use the parsed key to setup the TLS configuration.

Rationale:

The advantage of using a PEM file is due to its text-based, human-readable format, making it more versatile, as it can contain certificates, private keys, public keys and even certificate chain, compared to DER.

Needs:
- impl
- utest

#### Check given PEM file for proper unix file permission
`swdd~grpc-checks-given-PEM-file-for-proper-unix-file-permission~2`

Status: approved

When a PEM file is provided, the gRPC middleware shall check the given PEM file to have one of the following unix file permission:
* private keys - user readable and/or writable
* certificates - user readable and/or writable and/or group/other readable

Rationale:
This is the state of the art for handling keys and certificates as for security reasons certificates and keys shall not be read- and writable by groups and others.

Needs:
- impl
- utest

#### Activate mTLS on gRPC server when certificates and key are provided upon the start
`swdd~grpc-server-activate-mtls-when-certificates-and-key-provided-upon-start~1`

Status: approved

When the root certificate, the server certificate and the server key is provided upon start of the gRPC server, the gRPC server shall use the provided certificates and the key to activate mTLS for the gRPC communication between the involved parties.

Needs:
- impl
- itest

#### Deactivate mTLS on gRPC server no certificates and no key provided upon the start
`swdd~grpc-server-deactivate-mtls-when-no-certificates-and-no-key-provided-upon-start~1`

Status: approved

When no root certificate, no server certificate and no server key are provided upon start of the gRPC server, the gRPC server shall establish a gRPC communication between the involved parties without mTLS.

Rationale:
To avoid complexity, coming with mTLS configuration e.g. certificates generation and management, during development phase, mTLS can be activated on demand.

Needs:
- impl
- itest

#### Activate mTLS on gRPC agent connection when certificates and key are provided upon the start
`swdd~grpc-agent-activate-mtls-when-certificates-and-key-provided-upon-start~1`

Status: approved

When the root certificate, the agent certificate and the agent key is provided upon start of the gRPC agent connection, the gRPC agent client shall use the provided certificates and the key to activate mTLS for the gRPC communication between the involved parties.

Needs:
- impl
- itest

#### Deactivate mTLS on gRPC agent connection when no certificates and no key provided upon the start
`swdd~grpc-agent-deactivate-mtls-when-no-certificates-and-no-key-provided-upon-start~1`

Status: approved

When no root certificate, no agent certificate and no agent key are provided upon start of the gRPC agent connection, the gRPC agent client shall establish a gRPC communication between the involved parties without mTLS.

Rationale:
To avoid complexity, coming with mTLS configuration e.g. certificates generation and management, during development phase, mTLS can be activated on demand.

Needs:
- impl
- itest

#### Activate mTLS on gRPC cli connection when certificates and key are provided upon the start
`swdd~grpc-cli-activate-mtls-when-certificates-and-key-provided-upon-start~1`

Status: approved

When the root certificate, the cli certificate and the cli key is provided upon start of the gRPC cli connection, the gRPC cli client shall use the provided certificates and the key to activate mTLS for the gRPC communication between the involved parties.

Needs:
- impl
- itest

#### Deactivate mTLS on gRPC cli connection when no certificates and no key provided upon the start
`swdd~grpc-cli-deactivate-mtls-when-no-certificates-and-no-key-provided-upon-start~1`

Status: approved

When no root certificate, no cli certificate and no cli key are provided upon start of the gRPC cli connection, the gRPC cli client shall deactivate mTLS for the gRPC communication between the involved parties.

Rationale:
To avoid complexity, coming with mTLS configuration e.g. certificates generation and management, during development phase, mTLS can be activated on demand.

Needs:
- impl
- itest

### Forwarding Commands between Ankaios Server and Agent

The following diagram show how the gRPC Connection Middleware forwards messages between the Ankaios Server and Agent:

![Forwarding messages](plantuml/seq_forward_via_grpc.svg)

#### gRPC Server forwards FromServer messages to every gRPC Client in a single call
`swdd~grpc-server-forwards-from-server-messages-to-grpc-client~1`

Status: approved

When receiving FromServer messages from the Ankaios Agent, for all Agents that are recipients of messages, the gRPC Server shall forward all messages to a particular gRPC Client in a single call.

Tags:
- gRPC_Server

Needs:
- impl
- itest

#### gRPC Server logs undelivered client messages
`swdd~grpc-server-logs-undelivered-client-messages~1`

Status: approved

When a send to a gRPC client fails, the gRPC Server shall log a warning identifying the recipient, message type, and applicable request ID or workload names without logging the message payload.

Rationale:
Identifiers help diagnose missed messages without exposing workload configuration or log contents.

Tags:
- gRPC_Server

Needs:
- impl
- utest

#### gRPC Server uses Common to sort Commands according to agents
`swdd~grpc-server-sorts-commands-according-agents~1`

Status: approved

The gRPC Server uses functionality provided by the Common Library to find all Commands that need to be forwarded to a particular Agent.

Rationale:
The gRPC Server should not implement such functionality on its own as every Communication middleware would probably require the same sorting.

Tags:
- gRPC_Server

Needs:
- impl

#### gRPC Client forwards FromServer messages to Ankaios Agent
`swdd~grpc-client-forwards-from-server-messages-to-agent~1`

Status: approved

When receiving FromServer messages from the gRPC Server, the gRPC Client shall forward these messages to the Ankaios Agent.

Tags:
- gRPC_Client

Needs:
- impl
- utest
- itest

#### gRPC Client forwards ToServer messages to gRPC Agent Connection
`swdd~grpc-client-forwards-commands-to-grpc-agent-connection~1`

Status: approved

When receiving ToServer messages from the Ankaios Agent, the gRPC Client shall forward these messages to the gRPC Agent Connection.

Comment:
The gRPC Clients must also convert the commands to protobuf in order to forward them to the gRPC Agent Connection.

Tags:
- gRPC_Client

Needs:
- impl
- utest
- itest

#### gRPC Agent Connection forwards ToServer messages to Ankaios Server
`swdd~grpc-agent-connection-forwards-commands-to-server~1`

Status: approved

When receiving ToServer messages from the gRPC Client, the gRPC Agent Connection shall forward these messages to the Ankaios Server.

Comment:
The gRPC Agent Connection must also convert the commands from protobuf in order to forward them to the Ankaios Server.

Tags:
- gRPC_Agent_Connection

Needs:
- impl
- utest
- itest

#### gRPC Commander Connection forwards ToServer messages to Ankaios Server
`swdd~grpc-commander-connection-forwards-commands-to-server~1`

Status: approved

When receiving ToServer messages from the gRPC Client, the gRPC Commander Connection shall forward these messages to the Ankaios Server.

Comment:
The gRPC Commander Connection must also convert the commands from protobuf in order to forward them to the Ankaios Server.

Tags:
- gRPC_Commander_Connection

Needs:
- impl
- itest

### Handling connection interruptions

The following diagram shows how connection interruptions are handled by the gRPC Connection Middleware:

![Handling connection interruptions](plantuml/seq_handling_connection_interrupts.svg)

#### gRPC Agent Connection send AgentGone to Ankaios Server
`swdd~grpc-agent-connection-sends-agent-gone~2`

Status: approved

When the stream from the gRPC Client ends, either by a `Goodbye` message, by a regular end of the stream or by an interruption, and the stored from server channel of the agent still belongs to the closing connection, the gRPC Agent Connection shall perform the following actions in order:

1. remove the stored from server channel of the agent
2. send an AgentGone message to the Ankaios Server

Comment:
The `Goodbye` message is handled by the gRPC Agent Connection and not forwarded to the Ankaios Server.
If the agent has already connected again, the stored from server channel belongs to the new connection and neither of the actions is performed.

Rationale:
The Ankaios Server must know if the Agent is gone in order to take appropriate measures, e.g. cleaning up log campaigns.
A reconnected agent must not be reported as gone.

Tags:
- gRPC_Agent_Connection

Needs:
- impl
- utest
- itest

#### gRPC Agent Connection retires the replaced registration of a reconnecting agent
`swdd~grpc-agent-connection-retires-replaced-registration~1`

Status: approved

When the gRPC Agent Connection receives an AgentHello for an agent that already has a stored from server channel, the gRPC Agent Connection shall send an AgentGone message for the previous connection to the Ankaios Server before forwarding the AgentHello.

Rationale:
The Ankaios Server must clean up the resources of the previous connection, e.g. its log campaigns, before the agent is registered again.
As the replaced connection does not send an AgentGone when it ends, exactly one AgentGone is sent per connection.

Tags:
- gRPC_Agent_Connection

Needs:
- impl
- utest

#### gRPC Agent Connection serializes registration changes of an agent
`swdd~grpc-agent-connection-serializes-registration-changes~1`

Status: approved

The gRPC Agent Connection shall serialize the registration of an agent and the teardown of an agent connection with the same agent name by performing the following actions in order:

1. reserve the capacity for all messages of the change on the channel to the Ankaios Server
2. while holding the lock of the Agent Senders Map, change the stored from server channel and send the messages using the reserved capacity

Rationale:
A disconnect and a reconnect of the same agent can happen concurrently.
Serializing both ensures that the AgentGone and AgentHello messages reach the Ankaios Server in the same order as the registration changes and that a reconnecting agent is not dropped unintentionally.
As the capacity is reserved before the registration is changed, a canceled registration cannot leave a half-finished change.

Assumptions:
Sending a message with reserved capacity does neither block nor await and can thus be done while holding the lock.

Considered alternatives:
- **Asynchronous lock held while sending the messages**: rejected, as a canceled registration could leave the registration changed without the messages being sent.
- **Sending the messages after releasing the lock**: rejected, as concurrent changes could reach the Ankaios Server in a different order than the registration changes.

Tags:
- gRPC_Agent_Connection
- Agent_Senders_Map

Needs:
- impl
- utest

#### gRPC Agent Connection stops forwarding from a replaced stream
`swdd~grpc-agent-connection-rejects-forwarding-from-replaced-stream~1`

Status: approved

When an agent registration is replaced, the gRPC Agent Connection shall stop forwarding messages from the replaced stream, including messages awaiting capacity on the channel to the Ankaios Server.

Comment:
The connection uses the registration's retirement signal to stop reading and waiting for capacity. Before publishing a message, the connection verifies that it still owns the registration under the same lock used for registration and teardown.

Rationale:
A late message from the old stream could otherwise recreate a log campaign or event subscription after `AgentGone` has cleaned up the previous connection.

Tags:
- gRPC_Agent_Connection
- Agent_Senders_Map

Needs:
- impl
- utest
- itest

#### gRPC Commander Connection sends CommanderGone to Ankaios Server
`swdd~grpc-commander-connection-sends-commander-gone~1`

Status: approved

When the stream from a commander ends, either by a `Goodbye` message, by a regular end of the stream or by an interruption, the gRPC Commander Connection shall perform the following actions in order:

1. remove the stored from server channel of the commander
2. send a `CommanderGone` message containing the connection name of the closed connection to the Ankaios Server

Comment:
The `Goodbye` message is handled by the gRPC Commander Connection and not forwarded to the Ankaios Server.
The `CommanderGone` message is forwarded via internal communication channels to the Ankaios Server and thus not sent over the network.
The deprecated CLI connection uses the same message.
As each commander connection has a unique name, no serialization with a new registration is required.

Rationale:
The Ankaios Server must clean up the resources of a commander, e.g. its log campaigns and event subscriptions, regardless of how the connection ended.

Tags:
- gRPC_Commander_Connection

Needs:
- impl
- utest

#### gRPC retirement unblocks outbound forwarding
`swdd~grpc-retirement-unblocks-outbound-forwarding~1`

Status: approved

When a client registration is removed or replaced, the gRPC server shall close the retired response stream and release outbound sends waiting for capacity on that stream's response channel.

Rationale:
An unread retired stream must not block delivery of messages such as log cancellations to other clients. This applies to agents, commanders, and the deprecated CLI connection.

Tags:
- gRPC_Server
- Agent_Senders_Map

Needs:
- impl
- itest

#### gRPC client connection sends ServerGone to Ankaios agent
`swdd~grpc-client-connection-sends-server-gone-to-agent~2`

Status: approved

When an established connection from an Ankaios agent to the Ankaios server ends, either cleanly or with an error, the gRPC client connection shall perform the following actions in order:

1. Attempt to send exactly one `ServerGone` message to the Ankaios agent.
2. Return an error without reconnecting if the local agent manager's receiver is closed; otherwise, proceed with reconnection.

Comment:
The `ServerGone` message is forwarded via internal communication channels to the agent and thus not sent over the network.

Rationale:
The Ankaios agent must be notified when a connection ends so it can stop collecting logs for that connection.

Tags:
- gRPC_Client

Needs:
- impl
- itest

## Data view

The Structure of the objects used by the gRPC Communication Middleware is defined in the protobuf file located under [proto/grpc_api.proto](../../proto/grpc_api.proto).

## Error management view

Both gRPC Server and Client are developed in a way that handles connection interruptions. The Ankaios Agent and Server shall not fail if the connection is dropped. The connection is either reestablished or the appropriate actions are taken to inform that the connection is interrupted.

An example for such measures is informing the Ankaios Server that the Agent is gone. The Server can then mark all Workloads executed on this Agent with unknown execution state and inform other Agents about the current situation.

## Deployment view

The gRPC Communication Middleware is compiled with the Ankaios Server and Agent and deployed with them. This can be as well es on a single machine communicating over the localhost network (and maybe bypassing it using XDP and eBPF), or on separate machines.

## References

## Glossary

* gRPC: Google Remote Procedure Call - <https://grpc.io/>
* XDP: eXpress Data Path <https://en.wikipedia.org/wiki/Express_Data_Path>
* eBPF: <https://ebpf.io/>

<!-- markdownlint-disable-file MD004 MD022 MD032 -->
