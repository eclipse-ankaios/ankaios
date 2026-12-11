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

use ankaios_api::ank_base::WILDCARD_SYMBOL;
use common::PATH_SEPARATOR;

use std::{fmt::Display, sync::Arc};

pub type PathPatternMatchReason = String;

pub trait PathPattern {
    fn matches(&self, other: &[PathPatternSection]) -> (bool, PathPatternMatchReason);
}

#[derive(Clone, Debug, PartialEq)]
pub struct AllowPathPattern {
    sections: Vec<PathPatternSection>,
}

impl From<&str> for AllowPathPattern {
    fn from(value: &str) -> Self {
        Self {
            sections: parse_sections(value),
        }
    }
}

// [impl->swdd~agent-authorizing-matching-allow-rules~1]
impl PathPattern for AllowPathPattern {
    fn matches(&self, request_path: &[PathPatternSection]) -> (bool, PathPatternMatchReason) {
        if self.sections.len() > request_path.len()
            && !matches!(self.sections.as_slice(), [PathPatternSection::Wildcard])
        {
            return (false, String::new());
        }

        self.match_rule_with_path(request_path)
    }
}

impl AllowPathPattern {
    fn match_rule_with_path(
        &self,
        request_path: &[PathPatternSection],
    ) -> (bool, PathPatternMatchReason) {
        // [impl->swdd~agent-authorizing-rules-without-segments-never-match~1]
        if self.sections.is_empty() {
            return (false, "Empty filter masks in rules never match.".into());
        }

        // [impl->swdd~agent-authorizing-matching-allow-rule-elements~1]
        for (rule_section, request_section) in self.sections.iter().zip(request_path.iter()) {
            match (rule_section, request_section) {
                (PathPatternSection::Wildcard, PathPatternSection::Wildcard) => {}
                (PathPatternSection::Wildcard, PathPatternSection::String(_)) => {}
                (PathPatternSection::String(_), PathPatternSection::Wildcard) => {
                    return (false, String::new());
                }
                (PathPatternSection::String(rule), PathPatternSection::String(req)) => {
                    if rule != req {
                        return (false, String::new());
                    }
                }
            }
        }

        (
            true,
            self.sections
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("."),
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DenyPathPattern {
    sections: Vec<PathPatternSection>,
}

impl From<&str> for DenyPathPattern {
    fn from(value: &str) -> Self {
        Self {
            sections: parse_sections(value),
        }
    }
}

// [impl->swdd~agent-authorizing-matching-deny-rules~1]
impl PathPattern for DenyPathPattern {
    fn matches(&self, request_path: &[PathPatternSection]) -> (bool, PathPatternMatchReason) {
        self.match_rule_with_path(request_path)
    }
}

impl DenyPathPattern {
    fn match_rule_with_path(
        &self,
        request_path: &[PathPatternSection],
    ) -> (bool, PathPatternMatchReason) {
        // [impl->swdd~agent-authorizing-rules-without-segments-never-match~1]
        if self.sections.is_empty() {
            return (false, "Empty filter masks in rules never match.".into());
        }

        // [impl->swdd~agent-authorizing-matching-deny-rule-elements~1]
        for (rule_section, request_section) in self.sections.iter().zip(request_path.iter()) {
            match (rule_section, request_section) {
                (PathPatternSection::Wildcard, PathPatternSection::Wildcard) => {}
                (PathPatternSection::Wildcard, PathPatternSection::String(_)) => {}
                (PathPatternSection::String(_), PathPatternSection::Wildcard) => {}
                (PathPatternSection::String(rule), PathPatternSection::String(req)) => {
                    if rule != req {
                        return (false, String::new());
                    }
                }
            }
        }

        (
            true,
            self.sections
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("."),
        )
    }
}

pub trait PathPatternMatcher {
    fn matches(&self, other: &[PathPatternSection]) -> (bool, PathPatternMatchReason);
}

impl<T: PathPatternMatcher + std::fmt::Debug> PathPatternMatcher for Vec<Arc<T>> {
    fn matches(&self, path: &[PathPatternSection]) -> (bool, PathPatternMatchReason) {
        for rule in self {
            if let (true, reason) = rule.matches(path) {
                return (true, reason);
            }
        }
        (false, String::new())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum PathPatternSection {
    Wildcard,
    String(String),
}

impl From<&str> for PathPatternSection {
    fn from(value: &str) -> Self {
        if value == WILDCARD_SYMBOL {
            Self::Wildcard
        } else {
            Self::String(value.into())
        }
    }
}

impl Display for PathPatternSection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PathPatternSection::Wildcard => write!(f, "*"),
            PathPatternSection::String(s) => write!(f, "{}", s.clone()),
        }
    }
}

pub fn parse_sections(value: &str) -> Vec<PathPatternSection> {
    if value.is_empty() {
        Vec::new()
    } else {
        value.split(PATH_SEPARATOR).map(Into::into).collect()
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
    use super::{
        AllowPathPattern, DenyPathPattern, PathPattern, PathPatternSection, parse_sections,
    };

    impl From<Vec<PathPatternSection>> for AllowPathPattern {
        fn from(value: Vec<PathPatternSection>) -> Self {
            Self { sections: value }
        }
    }

    impl From<Vec<PathPatternSection>> for DenyPathPattern {
        fn from(value: Vec<PathPatternSection>) -> Self {
            Self { sections: value }
        }
    }

    // [utest->swdd~agent-authorizing-matching-allow-rules~1]
    // [utest->swdd~agent-authorizing-matching-allow-rule-elements~1]
    #[test]
    fn utest_allow_path_pattern() {
        let p = AllowPathPattern::from("some.pre.fix");

        assert!(p.matches(&parse_sections("some.pre.fix")).0);
        assert!(p.matches(&parse_sections("some.pre.fix.test")).0);
        assert!(!p.matches(&parse_sections("some.pre.*")).0);
        assert!(!p.matches(&parse_sections("some.*.fix.test")).0);
        assert!(!p.matches(&parse_sections("")).0);
        assert!(!p.matches(&parse_sections("some.pre")).0);
        assert!(!p.matches(&parse_sections("some.*")).0);
        assert!(!p.matches(&parse_sections("some.pre.fixtest")).0);
        assert!(!p.matches(&parse_sections("some.*.fixtest")).0);
        assert!(!p.matches(&parse_sections("some.pre.test")).0);
        assert!(!p.matches(&parse_sections("some.pre.test.2")).0);
    }

    // [utest->swdd~agent-authorizing-matching-allow-rules~1]
    // [utest->swdd~agent-authorizing-matching-allow-rule-elements~1]
    #[test]
    fn utest_allow_path_pattern_with_wildcard() {
        let p = AllowPathPattern::from("some.*.fix");

        assert!(p.matches(&parse_sections("some.pre.fix")).0);
        assert!(p.matches(&parse_sections("some.pre.fix.test")).0);
        assert!(!p.matches(&parse_sections("some.pre.*")).0);
        assert!(p.matches(&parse_sections("some.*.fix.test")).0);
        assert!(!p.matches(&parse_sections("some.pre")).0);
        assert!(!p.matches(&parse_sections("some.*")).0);
        assert!(!p.matches(&parse_sections("some.pre.fixtest")).0);
        assert!(!p.matches(&parse_sections("some.*.fixtest")).0);
        assert!(!p.matches(&parse_sections("some.pre.test")).0);
        assert!(!p.matches(&parse_sections("some.pre.test.2")).0);
        assert!(!p.matches(&parse_sections("some.pre.bla.fix")).0);
        assert!(p.matches(&parse_sections("some.pre2.fix")).0);
        assert!(p.matches(&parse_sections("some.pre2.fix.test")).0);
        assert!(!p.matches(&parse_sections("some.pre2")).0);
        assert!(!p.matches(&parse_sections("some.pre2.fixtest")).0);
        assert!(!p.matches(&parse_sections("some.pre2.test")).0);
        assert!(!p.matches(&parse_sections("some.pre2.test.2")).0);
    }

    // [utest->swdd~agent-authorizing-matching-allow-rules~1]
    #[test]
    fn utest_allow_path_pattern_with_wildcard_only() {
        let p = AllowPathPattern::from("*");

        assert!(p.matches(&parse_sections("")).0);
        assert!(p.matches(&parse_sections("*")).0);
        assert!(p.matches(&parse_sections("some")).0);
        assert!(p.matches(&parse_sections("some.pre.fix.test")).0);
    }

    // [utest->swdd~agent-authorizing-matching-allow-rules~1]
    #[test]
    fn utest_allow_path_pattern_with_wildcard_at_start() {
        let p = AllowPathPattern::from("*.workloads.some_workload");

        assert!(!p.matches(&parse_sections("")).0);
        assert!(!p.matches(&parse_sections("desiredState")).0);
        assert!(!p.matches(&parse_sections("*")).0);
        assert!(!p.matches(&parse_sections("desiredState.workloads")).0);
        assert!(!p.matches(&parse_sections("desiredState.*")).0);
        assert!(!p.matches(&parse_sections("*.workloads")).0);
        assert!(!p.matches(&parse_sections("desiredState.other")).0);
        assert!(
            p.matches(&parse_sections("desiredState.workloads.some_workload"))
                .0
        );
        assert!(!p.matches(&parse_sections("desiredState.workloads.*")).0);
        assert!(p.matches(&parse_sections("*.workloads.some_workload")).0);
        assert!(
            p.matches(&parse_sections("other.workloads.some_workload"))
                .0
        );
        assert!(
            p.matches(&parse_sections("desiredState.workloads.some_workload.tags"))
                .0
        );
    }

    // [utest->swdd~agent-authorizing-rules-without-segments-never-match~1]
    #[test]
    fn utest_empty_allow_path_pattern_does_not_match() {
        let p = AllowPathPattern::from("");

        assert!(!p.matches(&parse_sections("")).0);
        assert!(!p.matches(&parse_sections("some.pre")).0);
        assert!(!p.matches(&parse_sections("some.*")).0);
        assert!(!p.matches(&parse_sections("*.pre")).0);
    }

    // [utest->swdd~agent-authorizing-matching-deny-rules~1]
    // [utest->swdd~agent-authorizing-matching-deny-rule-elements~1]
    #[test]
    fn utest_deny_path_pattern() {
        let p = DenyPathPattern::from("some.pre.fix");

        assert!(p.matches(&parse_sections("")).0);
        assert!(p.matches(&parse_sections("some.pre")).0);
        assert!(p.matches(&parse_sections("some.pre.fix")).0);
        assert!(p.matches(&parse_sections("some.pre.*")).0);
        assert!(p.matches(&parse_sections("some.*.fix")).0);
        assert!(p.matches(&parse_sections("some.pre.fix.test")).0);
        assert!(!p.matches(&parse_sections("some2.pre")).0);
        assert!(!p.matches(&parse_sections("some2.pre.fix")).0);
        assert!(!p.matches(&parse_sections("some.pre.fix2")).0);
        assert!(!p.matches(&parse_sections("some.pre.fix2.test")).0);
    }

    // [utest->swdd~agent-authorizing-matching-deny-rules~1]
    // [utest->swdd~agent-authorizing-matching-deny-rule-elements~1]
    #[test]
    fn utest_deny_path_pattern_with_wildcard() {
        let p = DenyPathPattern::from("some.*.fix");

        assert!(p.matches(&parse_sections("")).0);
        assert!(p.matches(&parse_sections("some.pre")).0);
        assert!(p.matches(&parse_sections("some.pre.fix")).0);
        assert!(p.matches(&parse_sections("some.pre.fix.test")).0);
        assert!(p.matches(&parse_sections("some.pre.*")).0);
        assert!(p.matches(&parse_sections("some.*.fix")).0);
        assert!(!p.matches(&parse_sections("some2.pre")).0);
        assert!(!p.matches(&parse_sections("some2.pre.fix")).0);
        assert!(!p.matches(&parse_sections("some.pre.fix2")).0);
        assert!(!p.matches(&parse_sections("some.pre.fix2.test")).0);
        assert!(!p.matches(&parse_sections("some.pre.bla.fix")).0);
        assert!(p.matches(&parse_sections("some.pre2")).0);
        assert!(p.matches(&parse_sections("some.pre2.fix")).0);
        assert!(p.matches(&parse_sections("some.pre2.fix.test")).0);
        assert!(!p.matches(&parse_sections("some2.pre2")).0);
        assert!(!p.matches(&parse_sections("some2.pre2.fix")).0);
        assert!(!p.matches(&parse_sections("some.pre2.fix2")).0);
        assert!(!p.matches(&parse_sections("some.pre2.fix2.test")).0);
    }

    // [utest->swdd~agent-authorizing-matching-deny-rules~1]
    #[test]
    fn utest_deny_path_pattern_with_wildcard_only() {
        let p = DenyPathPattern::from("*");

        assert!(p.matches(&parse_sections("")).0);
        assert!(p.matches(&parse_sections("some")).0);
        assert!(p.matches(&parse_sections("some.pre.fix.test")).0);
    }

    // [utest->swdd~agent-authorizing-matching-deny-rules~1]
    #[test]
    fn utest_deny_path_pattern_with_wildcard_at_start() {
        let p = DenyPathPattern::from("*.pre.fix");

        assert!(p.matches(&parse_sections("")).0);
        assert!(!p.matches(&parse_sections("some.bla")).0);
        assert!(p.matches(&parse_sections("some.pre.fix")).0);
        assert!(p.matches(&parse_sections("other.pre.fix")).0);
    }

    // [utest->swdd~agent-authorizing-rules-without-segments-never-match~1]
    #[test]
    fn utest_empty_deny_path_pattern_does_not_match() {
        let p = DenyPathPattern::from("");

        assert!(!p.matches(&parse_sections("")).0);
        assert!(!p.matches(&parse_sections("some.pre")).0);
    }
}
