//! The questions Codex asks, as its transcript and its connection write them.

use std::collections::HashSet;

use reviewq_core::sessions::visible;
use reviewq_core::sessions::{Question, QuestionOption};
use serde::Deserialize;

const MAX_QUESTIONS: usize = 16;
const MAX_OPTIONS: usize = 32;
pub(crate) const ASYNC_FORM_BYTES: u64 = 48 * 1024;
pub(crate) const QUESTION_TOOL: &str = "request_user_input";

#[derive(Deserialize)]
#[serde(transparent)]
pub(crate) struct AsyncQuestions(AsyncQuestionList);

impl AsyncQuestions {
    pub(crate) fn project(self) -> Option<Vec<Question>> {
        match self.0 {
            AsyncQuestionList::Titled(values) => project_titled(values),
            AsyncQuestionList::Structured(values) => project_questions(values),
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum AsyncQuestionList {
    Titled(Vec<TitledQuestion>),
    Structured(Vec<ToolQuestion>),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TitledQuestion {
    title: String,
    options: Option<Vec<String>>,
    #[serde(default, alias = "is_secret")]
    is_secret: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolQuestion {
    id: String,
    header: String,
    question: String,
    options: Option<Vec<ToolOption>>,
    #[serde(default, alias = "is_other")]
    is_other: bool,
    #[serde(default, alias = "is_secret")]
    is_secret: bool,
}

#[derive(Deserialize)]
struct ToolOption {
    label: String,
    description: String,
}

pub fn project_questions(input: Vec<ToolQuestion>) -> Option<Vec<Question>> {
    if input.is_empty() || input.len() > MAX_QUESTIONS {
        return None;
    }
    let mut seen = HashSet::new();
    let mut questions = Vec::with_capacity(input.len());
    for question in input {
        if !visible(&question.id, 256, false)
            || !seen.insert(question.id.clone())
            || !visible(&question.header, 1024, false)
            || !visible(&question.question, 8192, true)
        {
            return None;
        }
        let options = question.options.unwrap_or_default();
        if options.len() > MAX_OPTIONS {
            return None;
        }
        let mut seen = HashSet::new();
        let mut projected = Vec::with_capacity(options.len());
        for option in options {
            if !visible(&option.label, 1024, false)
                || !seen.insert(option.label.clone())
                || option.description.len() > 4096
            {
                return None;
            }
            projected.push(QuestionOption {
                label: option.label,
                description: option.description,
                preview: None,
            });
        }
        questions.push(Question {
            id: question.id,
            header: question.header,
            prompt: question.question,
            options: projected,
            allows_other: question.is_other,
            secret: question.is_secret,
            multi_select: false,
        });
    }
    Some(questions)
}

fn project_titled(values: Vec<TitledQuestion>) -> Option<Vec<Question>> {
    if values.is_empty() || values.len() > MAX_QUESTIONS {
        return None;
    }
    values
        .into_iter()
        .enumerate()
        .map(|(index, value)| {
            let options = value.options.unwrap_or_default();
            if !visible(&value.title, 8192, true) || options.len() > MAX_OPTIONS {
                return None;
            }
            let mut seen = HashSet::new();
            let options = options
                .into_iter()
                .map(|label| {
                    (visible(&label, 1024, false) && seen.insert(label.clone())).then_some(
                        QuestionOption {
                            label,
                            description: String::new(),
                            preview: None,
                        },
                    )
                })
                .collect::<Option<Vec<_>>>()?;
            Some(Question {
                id: format!("question-{}", index + 1),
                header: String::new(),
                prompt: value.title,
                allows_other: true,
                secret: value.is_secret,
                multi_select: false,
                options,
            })
        })
        .collect()
}
