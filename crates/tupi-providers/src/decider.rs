//! d1 residente: `Decider` sobre o caminho nativo de decisão do mistral.rs.
#![cfg(feature = "local-mistral")]

use indexmap::IndexMap;
use mistralrs::{DecisionAnswer, DecisionQuestion, DecisionRequest, DecisionResponse};
use tupi_kernel::decide::{Answer, DecideError, Question};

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

#[cfg(test)]
mod tests {
    use super::*;
    use tupi_kernel::decide::ChoiceOption;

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
