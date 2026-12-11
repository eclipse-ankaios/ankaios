// Copyright (c) 2024 Elektrobit Automotive GmbH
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

mod path_pattern;
mod rules;

use crate::control_interface::authorizer::path_pattern::PathPattern;

use ankaios_api::ank_base::{
    AccessRightsRuleEnumSpec, AccessRightsRuleSpec, ControlInterfaceAccessSpec, ReadWriteEnum,
    Request, RequestContent,
};
use path_pattern::{AllowPathPattern, DenyPathPattern, PathPatternMatcher, parse_sections};
use rules::{LogRule, StateRule};

use std::{sync::Arc, vec};

#[cfg(test)]
use mockall::mock;

#[derive(Clone, Default, Debug, PartialEq)]
pub struct Authorizer {
    // Please note that the Arc references are not accessed from multiple threads.
    //
    // The Arc references are here to avoid cloning the rules. Rc does not work, as the whole object must be + Send
    // since the control interface task is spawned. The clones could have been avoided also with a common HashSet of
    // all StateRules and references in the read and write vectors.
    state_allow_write: Vec<Arc<StateRule<AllowPathPattern>>>,
    state_allow_read: Vec<Arc<StateRule<AllowPathPattern>>>,
    state_deny_write: Vec<Arc<StateRule<DenyPathPattern>>>,
    state_deny_read: Vec<Arc<StateRule<DenyPathPattern>>>,
    log_allow: Vec<LogRule>,
    log_deny: Vec<LogRule>,
}

#[cfg(test)]
mock! {
    #[derive(Debug)]
    pub Authorizer {
        pub fn authorize(&self, request: &Request) -> bool;
    }

    impl PartialEq for Authorizer {
        fn eq(&self, other: &Self) -> bool;
    }

    impl From<&ControlInterfaceAccessSpec> for Authorizer {
        fn from(value: &ControlInterfaceAccessSpec) -> Self;
    }
}

impl Authorizer {
    // [impl->swdd~agent-authorizing-request-operations~2]
    // [impl->swdd~agent-authorizing-condition-element-filter-mask-allowed~1]
    pub fn authorize(&self, request: &Request) -> bool {
        let Some(request_content) = &request.request_content else {
            log::info!(
                "Denying request '{}' as request content is None",
                request.request_id
            );
            return false;
        };

        match request_content {
            RequestContent::CompleteStateRequest(r) => Self::check_state_rules(
                &request.request_id,
                &r.field_mask,
                &self.state_allow_read,
                &self.state_deny_read,
            ),
            RequestContent::UpdateStateRequest(r) => Self::check_state_rules(
                &request.request_id,
                &r.update_mask,
                &self.state_allow_write,
                &self.state_deny_write,
            ),
            // [impl->swdd~agent-authorizing-update-state-dry-run-request~1]
            RequestContent::UpdateStateDryRunRequest(r) => Self::check_state_rules(
                &request.request_id,
                &r.update_mask,
                &self.state_allow_write,
                &self.state_deny_write,
            ),
            // [impl->swdd~agent-authorizing-logs-if-all-requested-workloads-allowed~1]
            RequestContent::LogsRequest(logs_request) => {
                let not_allowed_workload =
                    logs_request.workload_names.iter().find(|instance_name| {
                        !self
                            .log_allow
                            .iter()
                            .any(|allow_rule| allow_rule.matches(&instance_name.workload_name))
                    });

                if let Some(instance_name) = not_allowed_workload {
                    log::info!(
                        "Deny log request '{}' as workload '{}' is not present in the allow rules",
                        request.request_id,
                        instance_name.workload_name
                    );
                    return false;
                }

                if let Some(deny_reason) = logs_request
                    .workload_names
                    .iter()
                    .find(|instance_name| {
                        self.log_deny
                            .iter()
                            .any(|deny_rule| deny_rule.matches(&instance_name.workload_name))
                    })
                    .map(|instance_name| {
                        format!(
                            "denied by rule for workload '{}'",
                            instance_name.workload_name
                        )
                    })
                {
                    log::info!(
                        "Deny log request '{}' it is allowed, but also denied by '{}'",
                        request.request_id,
                        deny_reason
                    );
                    return false;
                }

                log::debug!("Log request '{}' is allowed", request.request_id);
                true
            }
            // [impl->swdd~agent-authorizing-logs-cancel-always-allowed~1]
            RequestContent::LogsCancelRequest(_) => true,
            RequestContent::EventsCancelRequest(_) => true,
        }
    }

    fn check_state_rules(
        request_id: &String,
        state_request_mask: &Vec<String>,
        allow_rules: &Vec<Arc<StateRule<AllowPathPattern>>>,
        deny_rules: &Vec<Arc<StateRule<DenyPathPattern>>>,
    ) -> bool {
        let request_mask = if state_request_mask.is_empty() {
            // [impl->swdd~agent-authorizing-request-without-filter-mask~2]
            &vec!["".into()]
        } else {
            state_request_mask
        };
        // [impl->swdd~agent-authorizing-all-elements-of-filter-mask-allowed~1]
        request_mask.iter().all(|path_string| {
            let path = parse_sections(path_string.as_str());

            // [impl->swdd~agent-authorizing-matching-allow-rules~1]
            let allow_reason = if let (true, reason) = allow_rules.matches(&path) {
                reason
            } else {
                log::info!(
                    "Denying mask '{path_string}' of request '{request_id}' as no rule matches",
                );
                return false;
            };

            // [impl->swdd~agent-authorizing-matching-deny-rules~1]
            let deny_reason = if let (true, reason) = deny_rules.matches(&path) {
                reason
            } else {
                log::debug!(
                    "Allow mask '{path_string}' of request '{request_id}' as '{allow_reason}' is allowed",
                );
                return true;
            };

            log::info!(
                "Deny mask '{path_string}' of request '{request_id}', also allowed by '{allow_reason}', as denied by '{deny_reason}'",
            );
            false
        })
    }
}

// [impl->swdd~agent-authorizing-request-operations~2]
impl From<&ControlInterfaceAccessSpec> for Authorizer {
    fn from(value: &ControlInterfaceAccessSpec) -> Self {
        struct ReadWriteFiltered<T: PathPattern> {
            state_read: Vec<Arc<StateRule<T>>>,
            state_write: Vec<Arc<StateRule<T>>>,
            log: Vec<LogRule>,
        }

        fn split_rules<T>(rule_list: &[AccessRightsRuleSpec]) -> ReadWriteFiltered<T>
        where
            T: PathPattern,
            T: for<'a> From<&'a str>,
        {
            let mut res: ReadWriteFiltered<T> = ReadWriteFiltered {
                state_read: vec![],
                state_write: vec![],
                log: vec![],
            };

            for access_rule in rule_list {
                match &access_rule.access_rights_rule_enum {
                    AccessRightsRuleEnumSpec::StateRule(state_rule) => {
                        let rule = Arc::new(StateRule::<T>::create(
                            state_rule
                                .filter_masks
                                .iter()
                                .map(|x| (**x).into())
                                .collect(),
                        ));
                        match state_rule.operation {
                            ReadWriteEnum::RwRead => res.state_read.push(rule),
                            ReadWriteEnum::RwWrite => res.state_write.push(rule),
                            ReadWriteEnum::RwReadWrite => {
                                res.state_read.push(rule.clone());
                                res.state_write.push(rule);
                            }
                            ReadWriteEnum::RwNothing => {}
                        }
                    }
                    AccessRightsRuleEnumSpec::LogRule(log_rule) => {
                        res.log.push(log_rule.workload_names.clone().into());
                    }
                }
            }

            res
        }

        let allow_rules = split_rules::<AllowPathPattern>(&value.allow_rules);
        let deny_rules = split_rules::<DenyPathPattern>(&value.deny_rules);

        Self {
            state_allow_write: allow_rules.state_write,
            state_allow_read: allow_rules.state_read,
            state_deny_write: deny_rules.state_write,
            state_deny_read: deny_rules.state_read,
            log_allow: allow_rules.log,
            log_deny: deny_rules.log,
        }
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
mod test {
    use super::{
        Authorizer, LogRule, StateRule,
        path_pattern::{AllowPathPattern, DenyPathPattern},
    };

    use ankaios_api::{
        ank_base::{
            AccessRightsRuleSpec, CompleteStateRequest, ControlInterfaceAccessSpec,
            LogsCancelRequest, LogsRequest, ReadWriteEnum, Request, RequestContent,
            UpdateStateDryRunRequest, UpdateStateRequest, WorkloadInstanceName,
        },
        test_utils::fixtures,
    };
    use std::sync::Arc;

    const MATCHING_PATH: &str = "matching.path";
    const MATCHING_PATH_2: &str = "matching.path.2";
    const NON_MATCHING_PATH: &str = "non.matching.path";
    const NON_EXISTING_WORKLOAD_NAME: &str = "non_existing_workload_name";

    type FieldMasks = Vec<String>;
    enum RuleType {
        StateAllowWrite(FieldMasks),
        StateDenyWrite(FieldMasks),
        StateAllowRead(FieldMasks),
        StateDenyRead(FieldMasks),
        StateAllowReadWrite(FieldMasks),
        StateDenyReadWrite(FieldMasks),
        LogAllow(Vec<String>),
        LogDeny(Vec<String>),
    }

    fn populate_authorizer(mut authorizer: Authorizer, rules: &[RuleType]) -> Authorizer {
        for rule in rules {
            match rule {
                RuleType::StateAllowWrite(masks) => {
                    let rule = Arc::new(StateRule::<AllowPathPattern>::create(
                        masks.iter().map(|x| x.as_str().into()).collect(),
                    ));
                    authorizer.state_allow_write.push(rule)
                }
                RuleType::StateDenyWrite(masks) => {
                    let rule = Arc::new(StateRule::<DenyPathPattern>::create(
                        masks.iter().map(|x| x.as_str().into()).collect(),
                    ));
                    authorizer.state_deny_write.push(rule)
                }
                RuleType::StateAllowRead(masks) => {
                    let rule = Arc::new(StateRule::<AllowPathPattern>::create(
                        masks.iter().map(|x| x.as_str().into()).collect(),
                    ));
                    authorizer.state_allow_read.push(rule)
                }
                RuleType::StateDenyRead(masks) => {
                    let rule = Arc::new(StateRule::<DenyPathPattern>::create(
                        masks.iter().map(|x| x.as_str().into()).collect(),
                    ));
                    authorizer.state_deny_read.push(rule)
                }
                RuleType::StateAllowReadWrite(masks) => {
                    let rule = Arc::new(StateRule::<AllowPathPattern>::create(
                        masks.iter().map(|x| x.as_str().into()).collect(),
                    ));
                    authorizer.state_allow_read.push(rule.clone());
                    authorizer.state_allow_write.push(rule);
                }
                RuleType::StateDenyReadWrite(masks) => {
                    let rule = Arc::new(StateRule::<DenyPathPattern>::create(
                        masks.iter().map(|x| x.as_str().into()).collect(),
                    ));
                    authorizer.state_deny_read.push(rule.clone());
                    authorizer.state_deny_write.push(rule.clone());
                }
                RuleType::LogAllow(names) => {
                    authorizer.log_allow.push(LogRule::from(
                        names
                            .iter()
                            .map(|name| name.as_str().into())
                            .collect::<Vec<_>>(),
                    ));
                }
                RuleType::LogDeny(names) => {
                    authorizer.log_deny.push(LogRule::from(
                        names
                            .iter()
                            .map(|name| name.as_str().into())
                            .collect::<Vec<_>>(),
                    ));
                }
            }
        }

        authorizer
    }

    fn create_authorizer(rules: &[RuleType]) -> Authorizer {
        populate_authorizer(Authorizer::default(), rules)
    }

    // [utest->swdd~agent-authorizing-request-without-filter-mask~2]
    #[test]
    fn utest_request_without_filter_mask() {
        let mut authorizer = Authorizer::default();
        let complete_state_request = Request {
            request_id: "".into(),
            request_content: Some(RequestContent::CompleteStateRequest(CompleteStateRequest {
                field_mask: vec![],
                subscribe_for_events: false,
            })),
        };
        let update_state_request = Request {
            request_id: "".into(),
            request_content: Some(RequestContent::UpdateStateRequest(Box::new(
                UpdateStateRequest {
                    new_state: Default::default(),
                    update_mask: vec![],
                },
            ))),
        };

        assert!(!authorizer.authorize(&complete_state_request));
        assert!(!authorizer.authorize(&update_state_request));

        authorizer = populate_authorizer(
            authorizer,
            &[RuleType::StateAllowReadWrite(vec!["*".into()])],
        );
        assert!(authorizer.authorize(&complete_state_request));
        assert!(authorizer.authorize(&update_state_request));

        authorizer = populate_authorizer(
            authorizer,
            &[RuleType::StateDenyReadWrite(vec!["*".into()])],
        );
        assert!(!authorizer.authorize(&complete_state_request));
        assert!(!authorizer.authorize(&update_state_request));
    }

    // [utest->swdd~agent-authorizing-request-operations~2]
    // [utest->swdd~agent-authorizing-matching-allow-rules~1]
    #[test]
    fn utest_scoped_leading_wildcard_rule_does_not_authorize_empty_masks() {
        // A rule scoped to one subtree must not authorize a request that names
        // no path at all. Both request kinds go through the shared matcher, so
        // both are checked here: an empty field mask is a complete-state read
        // and an empty update mask is a replacement-state write.
        let complete_state_request = Request {
            request_id: "".into(),
            request_content: Some(RequestContent::CompleteStateRequest(CompleteStateRequest {
                field_mask: vec![],
                subscribe_for_events: false,
            })),
        };
        let update_state_request = Request {
            request_id: "".into(),
            request_content: Some(RequestContent::UpdateStateRequest(Box::new(
                UpdateStateRequest {
                    new_state: Default::default(),
                    update_mask: vec![],
                },
            ))),
        };

        let authorizer = populate_authorizer(
            Authorizer::default(),
            &[RuleType::StateAllowReadWrite(vec![
                "*.workloads.some_workload".into(),
            ])],
        );

        assert!(!authorizer.authorize(&complete_state_request));
        assert!(!authorizer.authorize(&update_state_request));
    }

    // [utest->swdd~agent-authorizing-request-operations~2]
    // [utest->swdd~agent-authorizing-condition-element-filter-mask-allowed~1]
    #[test]
    fn utest_read_requests_operations() {
        let request = Request {
            request_id: "".into(),
            request_content: Some(RequestContent::CompleteStateRequest(CompleteStateRequest {
                field_mask: vec![MATCHING_PATH.into()],
                subscribe_for_events: false,
            })),
        };

        let authorizer = Authorizer::default();
        assert!(!authorizer.authorize(&request));
        let authorizer = create_authorizer(&[RuleType::StateAllowRead(vec![MATCHING_PATH.into()])]);
        assert!(authorizer.authorize(&request));
        let authorizer =
            create_authorizer(&[RuleType::StateAllowReadWrite(vec![MATCHING_PATH.into()])]);
        assert!(authorizer.authorize(&request));
        let authorizer =
            create_authorizer(&[RuleType::StateAllowWrite(vec![MATCHING_PATH.into()])]);
        assert!(!authorizer.authorize(&request));
        let authorizer = create_authorizer(&[
            RuleType::StateAllowRead(vec![MATCHING_PATH.into()]),
            RuleType::StateDenyRead(vec![MATCHING_PATH.into()]),
        ]);
        assert!(!authorizer.authorize(&request));
        let authorizer = create_authorizer(&[
            RuleType::StateAllowRead(vec![MATCHING_PATH.into()]),
            RuleType::StateDenyReadWrite(vec![MATCHING_PATH.into()]),
        ]);
        assert!(!authorizer.authorize(&request));
        let authorizer = create_authorizer(&[
            RuleType::StateAllowRead(vec![MATCHING_PATH.into()]),
            RuleType::StateDenyWrite(vec![MATCHING_PATH.into()]),
        ]);
        assert!(authorizer.authorize(&request));
    }

    // [utest->swdd~agent-authorizing-request-operations~2]
    // [utest->swdd~agent-authorizing-condition-element-filter-mask-allowed~1]
    #[test]
    fn utest_write_requests_operations() {
        let request = Request {
            request_id: "".into(),
            request_content: Some(RequestContent::UpdateStateRequest(Box::new(
                UpdateStateRequest {
                    new_state: Default::default(),
                    update_mask: vec![MATCHING_PATH.into()],
                },
            ))),
        };

        let authorizer = Authorizer::default();
        assert!(!authorizer.authorize(&request));
        let authorizer =
            create_authorizer(&[RuleType::StateAllowWrite(vec![MATCHING_PATH.into()])]);
        assert!(authorizer.authorize(&request));
        let authorizer =
            create_authorizer(&[RuleType::StateAllowReadWrite(vec![MATCHING_PATH.into()])]);
        assert!(authorizer.authorize(&request));
        let authorizer = create_authorizer(&[RuleType::StateAllowRead(vec![MATCHING_PATH.into()])]);
        assert!(!authorizer.authorize(&request));
        let authorizer = create_authorizer(&[
            RuleType::StateAllowWrite(vec![MATCHING_PATH.into()]),
            RuleType::StateDenyWrite(vec![MATCHING_PATH.into()]),
        ]);
        assert!(!authorizer.authorize(&request));
        let authorizer = create_authorizer(&[
            RuleType::StateAllowWrite(vec![MATCHING_PATH.into()]),
            RuleType::StateDenyReadWrite(vec![MATCHING_PATH.into()]),
        ]);
        assert!(!authorizer.authorize(&request));
        let authorizer = create_authorizer(&[
            RuleType::StateAllowWrite(vec![MATCHING_PATH.into()]),
            RuleType::StateDenyRead(vec![MATCHING_PATH.into()]),
        ]);
        assert!(authorizer.authorize(&request));
    }

    // [utest->swdd~agent-authorizing-update-state-dry-run-request~1]
    #[test]
    fn utest_update_state_dry_run_request_uses_write_rules() {
        let request = Request {
            request_id: "".into(),
            request_content: Some(RequestContent::UpdateStateDryRunRequest(Box::new(
                UpdateStateDryRunRequest {
                    new_state: Default::default(),
                    update_mask: vec![MATCHING_PATH.into()],
                },
            ))),
        };

        let authorizer = Authorizer::default();
        assert!(!authorizer.authorize(&request));
        let authorizer =
            create_authorizer(&[RuleType::StateAllowWrite(vec![MATCHING_PATH.into()])]);
        assert!(authorizer.authorize(&request));
        let authorizer =
            create_authorizer(&[RuleType::StateAllowReadWrite(vec![MATCHING_PATH.into()])]);
        assert!(authorizer.authorize(&request));
        let authorizer = create_authorizer(&[RuleType::StateAllowRead(vec![MATCHING_PATH.into()])]);
        assert!(!authorizer.authorize(&request));
        let authorizer = create_authorizer(&[
            RuleType::StateAllowWrite(vec![MATCHING_PATH.into()]),
            RuleType::StateDenyWrite(vec![MATCHING_PATH.into()]),
        ]);
        assert!(!authorizer.authorize(&request));
        let authorizer = create_authorizer(&[
            RuleType::StateAllowWrite(vec![MATCHING_PATH.into()]),
            RuleType::StateDenyReadWrite(vec![MATCHING_PATH.into()]),
        ]);
        assert!(!authorizer.authorize(&request));
        let authorizer = create_authorizer(&[
            RuleType::StateAllowWrite(vec![MATCHING_PATH.into()]),
            RuleType::StateDenyRead(vec![MATCHING_PATH.into()]),
        ]);
        assert!(authorizer.authorize(&request));
    }

    // [utest->swdd~agent-authorizing-all-elements-of-filter-mask-allowed~1]
    #[test]
    fn utest_matches_all_filter_entries() {
        let authorizer =
            create_authorizer(&[RuleType::StateAllowReadWrite(vec![MATCHING_PATH.into()])]);

        let request = Request {
            request_id: "".into(),
            request_content: Some(RequestContent::CompleteStateRequest(CompleteStateRequest {
                field_mask: vec![MATCHING_PATH.into(), MATCHING_PATH_2.into()],
                subscribe_for_events: false,
            })),
        };
        assert!(authorizer.authorize(&request));

        let request = Request {
            request_id: "".into(),
            request_content: Some(RequestContent::UpdateStateRequest(Box::new(
                UpdateStateRequest {
                    new_state: Default::default(),
                    update_mask: vec![MATCHING_PATH.into(), MATCHING_PATH_2.into()],
                },
            ))),
        };
        assert!(authorizer.authorize(&request));
    }

    // [utest->swdd~agent-authorizing-all-elements-of-filter-mask-allowed~1]
    #[test]
    fn utest_matches_not_all_filter_entries() {
        let authorizer =
            create_authorizer(&[RuleType::StateAllowReadWrite(vec![MATCHING_PATH.into()])]);

        let request = Request {
            request_id: "".into(),
            request_content: Some(RequestContent::CompleteStateRequest(CompleteStateRequest {
                field_mask: vec![MATCHING_PATH.into(), NON_MATCHING_PATH.into()],
                subscribe_for_events: false,
            })),
        };
        assert!(!authorizer.authorize(&request));

        let request = Request {
            request_id: "".into(),
            request_content: Some(RequestContent::UpdateStateRequest(Box::new(
                UpdateStateRequest {
                    new_state: Default::default(),
                    update_mask: vec![MATCHING_PATH.into(), NON_MATCHING_PATH.into()],
                },
            ))),
        };
        assert!(!authorizer.authorize(&request));
    }

    // [utest->swdd~agent-authorizing-logs-if-all-requested-workloads-allowed~1]
    #[test]
    fn utest_log_request_empty_is_allowed() {
        let request = Request {
            request_id: "".into(),
            request_content: Some(RequestContent::LogsRequest(LogsRequest {
                workload_names: vec![],
                follow: Some(false),
                tail: Some(-1),
                since: None,
                until: None,
            })),
        };

        let authorizer = Authorizer::default();
        assert!(authorizer.authorize(&request));
    }

    // [utest->swdd~agent-authorizing-logs-if-all-requested-workloads-allowed~1]
    #[test]
    fn utest_log_requests_general_cases() {
        let request = Request {
            request_id: "".into(),
            request_content: Some(RequestContent::LogsRequest(LogsRequest {
                workload_names: vec![WorkloadInstanceName {
                    workload_name: fixtures::WORKLOAD_NAMES[0].to_string(),
                    agent_name: fixtures::AGENT_NAMES[0].to_string(),
                    id: fixtures::WORKLOAD_IDS[0].to_string(),
                }],
                follow: Some(false),
                tail: Some(-1),
                since: None,
                until: None,
            })),
        };

        let authorizer = Authorizer::default();
        assert!(!authorizer.authorize(&request));

        let authorizer = create_authorizer(&[RuleType::LogAllow(vec![
            fixtures::WORKLOAD_NAMES[0].to_string(),
        ])]);
        assert!(authorizer.authorize(&request));

        let authorizer = create_authorizer(&[RuleType::LogDeny(vec![
            fixtures::WORKLOAD_NAMES[0].to_string(),
        ])]);
        assert!(!authorizer.authorize(&request));

        let authorizer = create_authorizer(&[
            RuleType::LogAllow(vec![fixtures::WORKLOAD_NAMES[0].to_string()]),
            RuleType::LogDeny(vec![fixtures::WORKLOAD_NAMES[0].to_string()]),
        ]);
        assert!(!authorizer.authorize(&request));

        let authorizer = create_authorizer(&[
            RuleType::LogAllow(vec![fixtures::WORKLOAD_NAMES[0].to_string()]),
            RuleType::LogDeny(vec![NON_EXISTING_WORKLOAD_NAME.into()]),
        ]);
        assert!(authorizer.authorize(&request));
    }

    // [utest->swdd~agent-authorizing-logs-if-all-requested-workloads-allowed~1]
    #[test]
    fn utest_log_requests_complex_cases() {
        fn request(workloads: &[&str]) -> Request {
            Request {
                request_id: "".into(),
                request_content: Some(RequestContent::LogsRequest(LogsRequest {
                    workload_names: workloads
                        .iter()
                        .map(|name| WorkloadInstanceName {
                            workload_name: name.to_string(),
                            agent_name: fixtures::AGENT_NAMES[0].to_string(),
                            id: fixtures::WORKLOAD_IDS[0].to_string(),
                        })
                        .collect(),
                    follow: Some(false),
                    tail: Some(-1),
                    since: None,
                    until: None,
                })),
            }
        }

        let authorizer = create_authorizer(&[
            RuleType::LogAllow(vec!["w1".into(), "w2".into(), "w3".into()]),
            RuleType::LogDeny(vec!["w3".into(), "w4".into(), "w5".into()]),
        ]);

        assert!(authorizer.authorize(&request(&["w1"])));
        assert!(authorizer.authorize(&request(&["w1", "w2"])));

        assert!(!authorizer.authorize(&request(&["w3"])));
        assert!(!authorizer.authorize(&request(&["w6"])));
        assert!(!authorizer.authorize(&request(&["w1", "w3"])));
        assert!(!authorizer.authorize(&request(&["w1", "w6"])));
        assert!(!authorizer.authorize(&request(&["w3", "w6"])));
    }

    // [utest->swdd~agent-authorizing-logs-cancel-always-allowed~1]
    #[test]
    fn utest_log_cancel_request() {
        let request = Request {
            request_id: "".into(),
            request_content: Some(RequestContent::LogsCancelRequest(LogsCancelRequest {})),
        };

        let authorizer = Authorizer::default();
        assert!(authorizer.authorize(&request));
        let authorizer = create_authorizer(&[RuleType::LogAllow(vec![
            fixtures::WORKLOAD_NAMES[0].to_string(),
        ])]);
        assert!(authorizer.authorize(&request));
        let authorizer = create_authorizer(&[RuleType::LogDeny(vec![
            fixtures::WORKLOAD_NAMES[0].to_string(),
        ])]);
        assert!(authorizer.authorize(&request));
        let authorizer = create_authorizer(&[
            RuleType::LogAllow(vec![fixtures::WORKLOAD_NAMES[0].to_string()]),
            RuleType::LogDeny(vec![fixtures::WORKLOAD_NAMES[0].to_string()]),
        ]);
        assert!(authorizer.authorize(&request));
    }

    // [utest->swdd~agent-authorizing-logs-if-all-requested-workloads-allowed~1]
    #[test]
    fn utest_log_requests_deny_rule_checks_later_wildcard_patterns() {
        fn request(workload: &str) -> Request {
            Request {
                request_id: "".into(),
                request_content: Some(RequestContent::LogsRequest(LogsRequest {
                    workload_names: vec![WorkloadInstanceName {
                        workload_name: workload.to_string(),
                        agent_name: fixtures::AGENT_NAMES[0].to_string(),
                        id: fixtures::WORKLOAD_IDS[0].to_string(),
                    }],
                    follow: Some(false),
                    tail: Some(-1),
                    since: None,
                    until: None,
                })),
            }
        }

        let authorizer = create_authorizer(&[
            RuleType::LogAllow(vec!["*".into()]),
            RuleType::LogDeny(vec!["audit_*".into(), "secret_*".into()]),
        ]);

        assert!(!authorizer.authorize(&request("audit_log")));
        assert!(!authorizer.authorize(&request("secret_store")));
        assert!(authorizer.authorize(&request("public_data")));
    }

    // [utest->swdd~agent-authorizing-logs-if-all-requested-workloads-allowed~1]
    #[test]
    fn utest_log_requests_allow_rule_checks_later_wildcard_patterns() {
        fn request(workload: &str) -> Request {
            Request {
                request_id: "".into(),
                request_content: Some(RequestContent::LogsRequest(LogsRequest {
                    workload_names: vec![WorkloadInstanceName {
                        workload_name: workload.to_string(),
                        agent_name: fixtures::AGENT_NAMES[0].to_string(),
                        id: fixtures::WORKLOAD_IDS[0].to_string(),
                    }],
                    follow: Some(false),
                    tail: Some(-1),
                    since: None,
                    until: None,
                })),
            }
        }

        let authorizer = create_authorizer(&[RuleType::LogAllow(vec![
            "frontend_*".into(),
            "backend_*".into(),
        ])]);

        assert!(authorizer.authorize(&request("frontend_web")));
        assert!(authorizer.authorize(&request("backend_api")));
        assert!(!authorizer.authorize(&request("public_data")));
    }

    // [utest->swdd~agent-authorizing-request-operations~2]
    #[test]
    fn utest_authorizer_from_control_interface_access() {
        let control_interface_access = ControlInterfaceAccessSpec {
            allow_rules: vec![
                AccessRightsRuleSpec::state_rule(
                    ReadWriteEnum::RwRead,
                    vec!["state.allow.read.mask".into()],
                ),
                AccessRightsRuleSpec::state_rule(
                    ReadWriteEnum::RwWrite,
                    vec!["state.allow.write.mask".into()],
                ),
                AccessRightsRuleSpec::state_rule(
                    ReadWriteEnum::RwReadWrite,
                    vec!["state.allow.read.write.mask".into()],
                ),
                AccessRightsRuleSpec::log_rule(vec!["allowed_workload".into()]),
            ],
            deny_rules: vec![
                AccessRightsRuleSpec::state_rule(
                    ReadWriteEnum::RwRead,
                    vec!["state.deny.read.mask".into()],
                ),
                AccessRightsRuleSpec::state_rule(
                    ReadWriteEnum::RwWrite,
                    vec!["state.deny.write.mask".into()],
                ),
                AccessRightsRuleSpec::state_rule(
                    ReadWriteEnum::RwReadWrite,
                    vec!["state.deny.read.write.mask".into()],
                ),
                AccessRightsRuleSpec::log_rule(vec!["denied_workload".into()]),
            ],
        };
        let authorizer = Authorizer::from(&control_interface_access);

        assert_eq!(
            authorizer.state_allow_read,
            vec![
                Arc::new(StateRule::create(vec!["state.allow.read.mask".into()])),
                Arc::new(StateRule::create(vec![
                    "state.allow.read.write.mask".into()
                ]))
            ]
        );
        assert_eq!(
            authorizer.state_allow_write,
            vec![
                Arc::new(StateRule::create(vec!["state.allow.write.mask".into()])),
                Arc::new(StateRule::create(vec![
                    "state.allow.read.write.mask".into()
                ]))
            ]
        );
        assert_eq!(
            authorizer.state_deny_read,
            vec![
                Arc::new(StateRule::create(vec!["state.deny.read.mask".into()])),
                Arc::new(StateRule::create(vec!["state.deny.read.write.mask".into()]))
            ]
        );
        assert_eq!(
            authorizer.state_deny_write,
            vec![
                Arc::new(StateRule::create(vec!["state.deny.write.mask".into()])),
                Arc::new(StateRule::create(vec!["state.deny.read.write.mask".into()]))
            ]
        );
        assert_eq!(
            authorizer.log_allow,
            vec![LogRule::from(vec!["allowed_workload".into()])]
        );
        assert_eq!(
            authorizer.log_deny,
            vec![LogRule::from(vec!["denied_workload".into()])]
        );

        // Check that the read_write rule is not duplicated in memory
        assert!(Arc::ptr_eq(
            &authorizer.state_allow_read[1],
            &authorizer.state_allow_write[1]
        ));
        assert!(Arc::ptr_eq(
            &authorizer.state_deny_read[1],
            &authorizer.state_deny_write[1]
        ));
    }
}
