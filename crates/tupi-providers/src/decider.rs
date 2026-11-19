//! d1 residente: `Decider` sobre o caminho nativo de decisão do mistral.rs.
#![cfg(feature = "local-mistral")]

use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

use indexmap::IndexMap;
use mistralrs::{DecisionAnswer, DecisionQuestion, DecisionRequest, DecisionResponse};
use tupi_kernel::decide::{Answer, DecideError, Decider, DeciderSlot, Question};

/// Identificador estável do decisor no slot e nos logs.
pub const MODEL_ID: &str = "d1-2b";
/// Janela declarada ao motor; a questão inteira precisa caber num batch.
pub const CONTEXT_TOKENS: usize = 8192;
const REPLY_TIMEOUT: Duration = Duration::from_secs(120);

/// Traduz o estado e as questões do Tupi em um pedido tipado do mistral.rs.
fn to_request(state: &str, questions: &[Question]) -> Result<DecisionRequest, DecideError> {
    let mut request = DecisionRequest::new(serde_json::Value::String(state.to_string()));
    for (index, question) in questions.iter().enumerate() {
        let name = format!("q{index}");
        let question = match question {
            Question::Noul { prompt } => DecisionQuestion::Noul {
                instructions: prompt.clone().into(),
                criteria: None,
            },
            Question::Choice { prompt, options } => {
                if options.is_empty() {
                    return Err(DecideError::Unsupported("choice sem opções".to_string()));
                }
                let criteria: IndexMap<String, Option<String>> = options
                    .iter()
                    .map(|option| (option.id.clone(), Some(option.description.clone())))
                    .collect();
                DecisionQuestion::Choice {
                    instructions: prompt.clone().into(),
                    criteria,
                    multiple: false,
                }
            }
            Question::Score { prompt, levels } => {
                if levels.len() < 2 {
                    return Err(DecideError::Unsupported(
                        "score exige 2 níveis".to_string(),
                    ));
                }
                DecisionQuestion::Score {
                    instructions: prompt.clone().into(),
                    criteria: levels.clone(),
                }
            }
        };
        request = request.with_question(name, question);
    }
    Ok(request)
}

/// Traduz as respostas do mistral.rs para o contrato do Tupi, na ordem das questões.
fn to_answers(
    questions: &[Question],
    response: DecisionResponse,
) -> Result<Vec<Answer>, DecideError> {
    if response.answers.len() != questions.len() {
        return Err(DecideError::Inference(format!(
            "resposta com {} itens para {} questões",
            response.answers.len(),
            questions.len()
        )));
    }
    let mut answers = Vec::with_capacity(questions.len());
    for index in 0..questions.len() {
        let name = format!("q{index}");
        let answer = response
            .answers
            .get(&name)
            .ok_or_else(|| DecideError::Inference(format!("resposta sem {name}")))?;
        answers.push(match answer {
            DecisionAnswer::Noul { noul } => Answer::Noul {
                value: *noul >= 0.5,
                confidence: noul.max(1.0 - noul) as f32,
            },
            DecisionAnswer::Choice {
                choice, confidence, ..
            } => Answer::Choice {
                id: choice
                    .clone()
                    .ok_or_else(|| DecideError::Unsupported("resposta sem escolha".to_string()))?,
                confidence: confidence.unwrap_or(0.0) as f32,
            },
            DecisionAnswer::Score { probabilities, .. } => {
                let (level, confidence) = probabilities
                    .iter()
                    .enumerate()
                    .map(|(position, (key, probability))| {
                        (key.parse::<usize>().unwrap_or(position), *probability)
                    })
                    .max_by(|left, right| left.1.total_cmp(&right.1))
                    .ok_or_else(|| DecideError::Inference("score sem probabilidades".to_string()))?;
                Answer::Score {
                    level,
                    confidence: confidence as f32,
                }
            }
            other => {
                return Err(DecideError::Unsupported(format!(
                    "resposta de tipo inesperado: {other:?}"
                )));
            }
        });
    }
    Ok(answers)
}

struct Job {
    state: String,
    questions: Vec<Question>,
    reply: std::sync::mpsc::Sender<Result<Vec<Answer>, DecideError>>,
}

/// Decisor residente: envia o trabalho para a thread dona do modelo.
pub struct MistralDecider {
    jobs: Mutex<std::sync::mpsc::Sender<Job>>,
}

impl MistralDecider {
    fn spawn(model: Arc<mistralrs::Model>) -> Result<Self, DecideError> {
        let (sender, receiver) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("tupi-d1".to_string())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        while let Ok(job) = receiver.recv() {
                            let _ = job.reply.send(Err(DecideError::Inference(format!(
                                "runtime do d1: {error}"
                            ))));
                        }
                        return;
                    }
                };
                while let Ok(job) = receiver.recv() {
                    let result = to_request(&job.state, &job.questions)
                        .and_then(|request| {
                            runtime
                                .block_on(model.send_decision_request(request))
                                .map_err(|error| {
                                    DecideError::Inference(format!("inferência do d1: {error}"))
                                })
                        })
                        .and_then(|response| to_answers(&job.questions, response));
                    let _ = job.reply.send(result);
                }
            })
            .map_err(|error| DecideError::Inference(format!("thread do d1: {error}")))?;
        Ok(Self {
            jobs: Mutex::new(sender),
        })
    }
}

impl Decider for MistralDecider {
    fn model_id(&self) -> &str {
        MODEL_ID
    }

    fn decide(&self, state: &str, questions: &[Question]) -> Result<Vec<Answer>, DecideError> {
        let (reply, receiver) = mpsc::channel();
        let job = Job {
            state: state.to_string(),
            questions: questions.to_vec(),
            reply,
        };
        self.jobs
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .send(job)
            .map_err(|_| DecideError::Inference("d1 indisponível".to_string()))?;
        await_reply(receiver, REPLY_TIMEOUT)
    }
}

fn await_reply(
    receiver: mpsc::Receiver<Result<Vec<Answer>, DecideError>>,
    timeout: Duration,
) -> Result<Vec<Answer>, DecideError> {
    match receiver.recv_timeout(timeout) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(DecideError::Inference(format!(
            "d1 não respondeu em {timeout:?}"
        ))),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(DecideError::Inference("d1 encerrou".to_string()))
        }
    }
}

/// Slot de processo: quem consulta o d1 lê daqui, sem carregar pesos.
pub fn slot() -> &'static DeciderSlot {
    static SLOT: OnceLock<DeciderSlot> = OnceLock::new();
    SLOT.get_or_init(DeciderSlot::empty)
}

/// Baixa pesos e projector, carrega o modelo e preenche o slot global.
pub async fn warm(base: &Path, fetcher: &dyn tupi_infer::Fetcher) -> Result<(), DecideError> {
    warm_with(slot(), base, fetcher).await
}

/// Variante testável: preenche o slot recebido, sem tocar no global.
pub async fn warm_with(
    slot: &DeciderSlot,
    base: &Path,
    fetcher: &dyn tupi_infer::Fetcher,
) -> Result<(), DecideError> {
    let weights = tupi_infer::ensure_decider_model(base, fetcher)
        .await
        .map_err(|error| DecideError::Unavailable(format!("download do d1: {error}")))?;
    tupi_infer::ensure_decider_projector(base, fetcher)
        .await
        .map_err(|error| DecideError::Unavailable(format!("download do projector do d1: {error}")))?;
    let dir = weights
        .parent()
        .ok_or_else(|| DecideError::Unavailable("caminho do d1 sem diretório".to_string()))?;
    let file = weights
        .file_name()
        .ok_or_else(|| DecideError::Unavailable("caminho do d1 sem arquivo".to_string()))?
        .to_string_lossy()
        .to_string();
    let model = mistralrs::GgufModelBuilder::new(
        dir.to_string_lossy().to_string(),
        vec![file],
    )
    .with_mmproj_files(vec![tupi_infer::D1_MMPROJ_FILE.to_string()])
    .with_max_model_len(CONTEXT_TOKENS)
    .with_max_num_seqs(1)
    .build()
    .await
    .map_err(|error| DecideError::Unavailable(format!("carga do d1: {error}")))?;
    let decider = Arc::new(MistralDecider::spawn(Arc::new(model))?);
    slot.set(decider);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tupi_kernel::decide::ChoiceOption;

    struct FailingFetcher;

    #[async_trait::async_trait]
    impl tupi_infer::Fetcher for FailingFetcher {
        async fn download(
            &self,
            _url: &str,
            dest: &std::path::Path,
        ) -> Result<u64, tupi_infer::InferError> {
            std::fs::write(dest, b"errado")?;
            Ok(7)
        }
    }

    #[tokio::test]
    async fn warm_failure_leaves_the_slot_empty() {
        let dir = tempfile::tempdir().unwrap();
        let slot = tupi_kernel::decide::DeciderSlot::empty();
        let result = warm_with(&slot, dir.path(), &FailingFetcher).await;
        assert!(
            matches!(result, Err(DecideError::Unavailable(_))),
            "{result:?}"
        );
        assert!(slot.get().is_none());
    }

    #[test]
    fn a_dropped_worker_becomes_an_error_not_a_hang() {
        let (sender, receiver) = std::sync::mpsc::channel();
        drop(sender);
        let result = await_reply(receiver, std::time::Duration::from_millis(10));
        assert!(matches!(result, Err(DecideError::Inference(_))), "{result:?}");
    }

    #[tokio::test]
    #[ignore = "baixa/carrega ~1,3 GB; só roda com os GGUF no cache"]
    async fn d1_answers_real_questions() {
        let base = std::path::PathBuf::from(std::env::var("HOME").unwrap()).join(".tupi");
        if !tupi_infer::download::decider_model_path(&base).exists()
            || !tupi_infer::download::decider_projector_path(&base).exists()
        {
            eprintln!("d1 ausente no cache; smoke não rodou");
            return;
        }
        warm(&base, &tupi_infer::HttpFetcher)
            .await
            .expect("d1 carrega");
        let decider = slot().get().expect("slot preenchido");
        let answers = decider
            .decide(
                "O cliente pediu ajuda urgente.",
                &[
                    Question::Noul {
                        prompt: "É urgente?".into(),
                    },
                    Question::Choice {
                        prompt: "Qual o tom?".into(),
                        options: vec![
                            ChoiceOption::new("calmo", "pedido tranquilo"),
                            ChoiceOption::new("urgente", "pedido com prazo"),
                        ],
                    },
                    Question::Score {
                        prompt: "Qual o risco?".into(),
                        levels: vec!["baixo".into(), "médio".into(), "alto".into()],
                    },
                ],
            )
            .expect("d1 responde");
        assert_eq!(answers.len(), 3);
        for answer in answers {
            assert!(
                (0.0..=1.0).contains(&answer.confidence()),
                "{answer:?}"
            );
        }
    }

    #[test]
    fn noul_and_choice_become_typed_questions_in_order() {
        let questions = vec![
            Question::Noul {
                prompt: "urgente?".into(),
            },
            Question::Choice {
                prompt: "tipo?".into(),
                options: vec![
                    ChoiceOption::new("bug", "corrige comportamento"),
                    ChoiceOption::new("feature", "capacidade nova"),
                ],
            },
        ];
        let request = to_request("cliente pediu ajuda", &questions).unwrap();
        assert_eq!(request.questions.len(), 2);
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(json["state"], "cliente pediu ajuda");
        assert_eq!(json["questions"]["q0"]["type"], "noul");
        assert_eq!(json["questions"]["q0"]["instructions"], "urgente?");
        assert_eq!(json["questions"]["q1"]["type"], "choice");
        assert_eq!(
            json["questions"]["q1"]["criteria"]["bug"],
            "corrige comportamento"
        );
        assert_eq!(
            json["questions"]["q1"]["criteria"]["feature"],
            "capacidade nova"
        );
    }

    #[test]
    fn score_levels_become_criteria_and_empty_questions_are_refused() {
        let request = to_request(
            "estado",
            &[Question::Score {
                prompt: "risco?".into(),
                levels: vec!["baixo".into(), "alto".into()],
            }],
        )
        .unwrap();
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(json["questions"]["q0"]["type"], "score");
        assert_eq!(json["questions"]["q0"]["criteria"][1], "alto");

        let empty_choice = Question::Choice {
            prompt: "p".into(),
            options: Vec::new(),
        };
        assert!(matches!(
            to_request("s", &[empty_choice]),
            Err(DecideError::Unsupported(_))
        ));
        let empty_score = Question::Score {
            prompt: "p".into(),
            levels: Vec::new(),
        };
        assert!(matches!(
            to_request("s", &[empty_score]),
            Err(DecideError::Unsupported(_))
        ));
    }

    #[test]
    fn answers_carry_the_winning_label_and_its_probability() {
        let questions = vec![
            Question::Noul { prompt: "p".into() },
            Question::Noul { prompt: "p".into() },
            Question::Choice {
                prompt: "p".into(),
                options: vec![ChoiceOption::new("a", "a"), ChoiceOption::new("b", "b")],
            },
            Question::Score {
                prompt: "p".into(),
                levels: vec!["l0".into(), "l1".into(), "l2".into()],
            },
        ];
        let response = DecisionResponse {
            answers: [
                ("q0".to_string(), DecisionAnswer::Noul { noul: 0.8 }),
                ("q1".to_string(), DecisionAnswer::Noul { noul: 0.5 }),
                (
                    "q2".to_string(),
                    DecisionAnswer::Choice {
                        choice: Some("b".into()),
                        choices: None,
                        confidence: Some(0.7),
                        probabilities: [("a".to_string(), 0.3), ("b".to_string(), 0.7)]
                            .into_iter()
                            .collect(),
                    },
                ),
                (
                    "q3".to_string(),
                    DecisionAnswer::Score {
                        score: 1.2,
                        confidence: 0.6,
                        probabilities: [
                            ("0".to_string(), 0.2),
                            ("1".to_string(), 0.6),
                            ("2".to_string(), 0.2),
                        ]
                        .into_iter()
                        .collect(),
                        legend: Default::default(),
                    },
                ),
            ]
            .into_iter()
            .collect(),
            usage: mistralrs::DecisionUsage {
                input_tokens: 10,
                output_tokens: 0,
            },
        };
        let answers = to_answers(&questions, response).unwrap();
        assert_eq!(
            answers[0],
            Answer::Noul {
                value: true,
                confidence: 0.8_f32
            }
        );
        assert_eq!(
            answers[1],
            Answer::Noul {
                value: true,
                confidence: 0.5_f32
            }
        );
        assert_eq!(
            answers[2],
            Answer::Choice {
                id: "b".into(),
                confidence: 0.7_f32
            }
        );
        assert_eq!(
            answers[3],
            Answer::Score {
                level: 1,
                confidence: 0.6_f32
            }
        );
    }

    #[test]
    fn an_answer_out_of_order_or_without_a_choice_is_an_error() {
        let questions = vec![Question::Noul { prompt: "p".into() }];
        let missing = DecisionResponse {
            answers: Default::default(),
            usage: mistralrs::DecisionUsage {
                input_tokens: 0,
                output_tokens: 0,
            },
        };
        assert!(matches!(
            to_answers(&questions, missing),
            Err(DecideError::Inference(_))
        ));

        let no_choice = DecisionResponse {
            answers: [(
                "q0".to_string(),
                DecisionAnswer::Choice {
                    choice: None,
                    choices: None,
                    confidence: None,
                    probabilities: Default::default(),
                },
            )]
            .into_iter()
            .collect(),
            usage: mistralrs::DecisionUsage {
                input_tokens: 0,
                output_tokens: 0,
            },
        };
        assert!(matches!(
            to_answers(&questions, no_choice),
            Err(DecideError::Unsupported(_))
        ));
    }
}
