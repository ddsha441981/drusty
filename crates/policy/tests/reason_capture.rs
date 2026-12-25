//! Scripted screening reason-capture fixtures (T-056): configured Hinglish
//! screening question, cheap-tier reason category extraction, raw-number
//! refusal before the model and typed failure paths. No database required.

use std::collections::VecDeque;
use std::io::Write;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_util::stream;
use policy::{
    ReasonCapture, ReasonError, ReasonQuestionConfig, DEFAULT_REASON_QUESTION,
    MAX_REASON_ANSWER_CHARS,
};
use ports::{Brain, BrainError, BrainRequest, Role, TokenChunk, TokenStream};

const MODEL: &str = "qwen/qwen3.7-flash";

#[derive(Debug, Clone, PartialEq)]
struct SeenRequest {
    model: String,
    temperature: Option<f32>,
    system: String,
    user: String,
}

struct ScriptedBrain {
    replies: Mutex<VecDeque<Result<String, BrainError>>>,
    seen: Mutex<Vec<SeenRequest>>,
}

impl ScriptedBrain {
    fn new(replies: Vec<Result<String, BrainError>>) -> Self {
        Self {
            replies: Mutex::new(VecDeque::from(replies)),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn seen(&self) -> Vec<SeenRequest> {
        match self.seen.lock() {
            Ok(list) => list.clone(),
            Err(_) => Vec::new(),
        }
    }
}

#[async_trait]
impl Brain for ScriptedBrain {
    async fn stream(&self, req: &BrainRequest<'_>) -> Result<TokenStream, BrainError> {
        let system = req
            .messages
            .iter()
            .find(|message| message.role == Role::System)
            .map(|message| message.content.to_owned())
            .unwrap_or_default();
        let user = req
            .messages
            .iter()
            .find(|message| message.role == Role::User)
            .map(|message| message.content.to_owned())
            .unwrap_or_default();
        match self.seen.lock() {
            Ok(mut seen) => seen.push(SeenRequest {
                model: req.model.to_owned(),
                temperature: req.temperature,
                system,
                user,
            }),
            Err(_) => return Err(BrainError::ServerError),
        }
        let reply = match self.replies.lock() {
            Ok(mut replies) => replies
                .pop_front()
                .unwrap_or(Err(BrainError::StreamDropped)),
            Err(_) => return Err(BrainError::ServerError),
        };
        match reply {
            Ok(text) => Ok(Box::pin(stream::iter(vec![Ok(TokenChunk { text })]))),
            Err(err) => Err(err),
        }
    }
}

fn write_line(line: &str) {
    let _ = writeln!(std::io::stderr().lock(), "{line}");
}

#[tokio::test]
async fn captures_configured_category_from_hinglish_answer(
) -> Result<(), Box<dyn std::error::Error>> {
    let brain = Arc::new(ScriptedBrain::new(vec![Ok(
        r#"{"reason":"interview"}"#.to_owned()
    )]));
    let config = ReasonQuestionConfig::default();
    let capture = ReasonCapture::new(brain.clone(), MODEL, config)?;
    assert_eq!(capture.question(), DEFAULT_REASON_QUESTION);
    let instruction = capture.screening_instruction();
    assert!(instruction.contains(DEFAULT_REASON_QUESTION));

    let answer = "Mujhe kal ke job interview ke baare me baat karni thi";
    let category = capture.capture(answer).await?;
    assert_eq!(category.as_str(), "interview");

    let seen = brain.seen();
    assert_eq!(seen.len(), 1);
    if let Some(req) = seen.first() {
        assert_eq!(req.model, MODEL);
        assert_eq!(req.temperature, Some(0.0));
        assert_eq!(req.user, answer);
        assert!(req.system.contains("interview, family, friend"));
        assert!(req.system.contains("JSON object"));
        assert!(!req.system.contains(answer));
    }
    write_line(&format!(
        "reason fixture capture: question={DEFAULT_REASON_QUESTION:?} category={} instruction={instruction:?}",
        category.as_str()
    ));
    Ok(())
}

#[tokio::test]
async fn custom_question_and_categories_parse_fenced_response(
) -> Result<(), Box<dyn std::error::Error>> {
    let brain = Arc::new(ScriptedBrain::new(vec![Ok(
        "Result:\n```json\n{\"reason\":\"Job_Interview\",\"extra\":1}\n```".to_owned(),
    )]));
    let config = ReasonQuestionConfig::from_json(&serde_json::json!({
        "question": "Aap kis liye call kar rahe hain?",
        "categories": ["job_interview", "family", "other"]
    }))?;
    let capture = ReasonCapture::new(brain.clone(), MODEL, config)?;
    assert_eq!(capture.question(), "Aap kis liye call kar rahe hain?");
    let category = capture.capture("Interview ke liye").await?;
    assert_eq!(category.as_str(), "job_interview");
    let seen = brain.seen();
    if let Some(req) = seen.first() {
        assert!(req.system.contains("job_interview, family, other"));
        assert!(!req.system.contains("delivery"));
    }
    Ok(())
}

#[tokio::test]
async fn rejects_bad_answers_before_model_and_surfaces_typed_errors(
) -> Result<(), Box<dyn std::error::Error>> {
    let brain = Arc::new(ScriptedBrain::new(vec![
        Ok(r#"{"reason":"not_allowed"}"#.to_owned()),
        Err(BrainError::RateLimited),
    ]));
    let capture = ReasonCapture::new(brain.clone(), MODEL, ReasonQuestionConfig::default())?;

    assert!(matches!(
        capture.capture("   ").await,
        Err(ReasonError::InvalidAnswer("answer"))
    ));
    let too_long = "a".repeat(MAX_REASON_ANSWER_CHARS + 1);
    assert!(matches!(
        capture.capture(&too_long).await,
        Err(ReasonError::InvalidAnswer("answer"))
    ));
    assert!(matches!(
        capture.capture("Mera number 9876543210 hai").await,
        Err(ReasonError::InvalidAnswer("raw_number"))
    ));
    assert!(
        brain.seen().is_empty(),
        "bad answers must not call the model"
    );

    assert_eq!(
        capture.capture("Family function ke liye").await,
        Err(ReasonError::InvalidResponse("reason"))
    );
    assert_eq!(
        capture.capture("Family function ke liye").await,
        Err(ReasonError::Brain(BrainError::RateLimited))
    );
    assert!(matches!(
        ReasonCapture::new(brain, "", ReasonQuestionConfig::default()),
        Err(ReasonError::InvalidConfig("model"))
    ));
    Ok(())
}
