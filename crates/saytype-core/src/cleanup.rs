use std::collections::HashSet;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::supervisor::ServerEndpoint;

#[derive(Debug, Clone)]
pub struct CleanupOutcome {
    pub text: String,
    pub applied: bool,
    pub note: Option<String>,
    pub elapsed_ms: u64,
}

#[derive(Deserialize)]
struct CompletionResponse {
    content: Option<String>,
    stop_type: Option<String>,
    truncated: Option<bool>,
}

pub struct CleanupClient {
    agent: ureq::Agent,
}

impl CleanupClient {
    pub fn new(timeout_ms: u64) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_millis(timeout_ms.max(500))))
            .build()
            .into();
        Self { agent }
    }

    pub fn clean(
        &self,
        raw: &str,
        language: &str,
        endpoint: Option<&ServerEndpoint>,
    ) -> CleanupOutcome {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return CleanupOutcome {
                text: String::new(),
                applied: false,
                note: None,
                elapsed_ms: 0,
            };
        }

        let unsupported = match language {
            "uk" => Some("Ukrainian"),
            "pl" => Some("Polish"),
            _ => None,
        };
        if let Some(name) = unsupported {
            return CleanupOutcome {
                text: trimmed.to_string(),
                applied: false,
                note: Some(format!("Cleanup is not supported for {name}")),
                elapsed_ms: 0,
            };
        }

        let Some(ep) = endpoint else {
            return CleanupOutcome {
                text: trimmed.to_string(),
                applied: false,
                note: Some("Cleanup server offline".to_string()),
                elapsed_ms: 0,
            };
        };

        let single_line = trimmed.replace(['\r', '\n'], " ");
        let prompt = format!("text: {single_line}\nout:");
        // Dynamic prediction budget scaled to input length to cap runaway generations.
        let n_predict = ((single_line.chars().count() as f32 * 1.45) as u32 + 24).clamp(64, 1536);

        let payload = serde_json::json!({
            "prompt": prompt,
            "temperature": 0,
            "n_predict": n_predict,
            "cache_prompt": true
        });

        let auth = format!("Bearer {}", ep.api_key);
        let t0 = Instant::now();
        let resp = match self
            .agent
            .post(&format!("{}/completion", ep.base_url))
            .header("Authorization", &auth)
            .header("Content-Type", "application/json")
            .send(payload.to_string())
        {
            Ok(r) => r,
            Err(e) => {
                let note = match e {
                    ureq::Error::Timeout(_) => "Cleanup timed out",
                    _ => "Cleanup unavailable",
                };
                return CleanupOutcome {
                    text: trimmed.to_string(),
                    applied: false,
                    note: Some(note.to_string()),
                    elapsed_ms: t0.elapsed().as_millis() as u64,
                };
            }
        };

        let elapsed_ms = t0.elapsed().as_millis() as u64;
        if resp.status().as_u16() != 200 {
            return CleanupOutcome {
                text: trimmed.to_string(),
                applied: false,
                note: Some("Cleanup unavailable".to_string()),
                elapsed_ms,
            };
        }

        let body_str = match resp.into_body().read_to_string() {
            Ok(s) => s,
            Err(_) => {
                return CleanupOutcome {
                    text: trimmed.to_string(),
                    applied: false,
                    note: Some("Cleanup response invalid".to_string()),
                    elapsed_ms,
                };
            }
        };
        let parsed: CompletionResponse = match serde_json::from_str(&body_str) {
            Ok(p) => p,
            Err(_) => {
                return CleanupOutcome {
                    text: trimmed.to_string(),
                    applied: false,
                    note: Some("Cleanup response invalid".to_string()),
                    elapsed_ms,
                };
            }
        };

        let candidate = normalize_output(parsed.content.as_deref().unwrap_or(""));
        match validate_cleanup(
            trimmed,
            &candidate,
            parsed.stop_type.as_deref(),
            parsed.truncated.unwrap_or(false),
        ) {
            Ok(()) => CleanupOutcome {
                text: candidate,
                applied: true,
                note: None,
                elapsed_ms,
            },
            Err(reason) => CleanupOutcome {
                text: trimmed.to_string(),
                applied: false,
                note: Some(reason.to_string()),
                elapsed_ms,
            },
        }
    }
}

pub fn normalize_output(raw: &str) -> String {
    let mut out = raw.trim_end_matches(['\r', '\n']);
    if let Some(stripped) = out.strip_prefix(' ') {
        out = stripped;
    }
    out.to_string()
}

fn tokenize_words(s: &str) -> Vec<String> {
    s.replace('’', "'")
        .split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '-')
        .filter(|w| !w.is_empty())
        .map(|w| w.trim_matches(['-', '\'']).to_lowercase())
        .filter(|w| !w.is_empty())
        .collect()
}

/// Only unambiguous vocal fillers are excluded from word-count retention checks.
/// Context-sensitive words (e.g. "короче", "вот", "like") are NEVER blacklisted.
fn is_pure_filler(w: &str) -> bool {
    matches!(
        w,
        "uh" | "um" | "umm" | "er" | "erm" | "hmm" | "ээ" | "э-э" | "эээ" | "эм" | "мм" | "ммм"
    )
}

fn is_negation(w: &str) -> bool {
    matches!(
        w,
        "не" | "ни" | "нет" | "not" | "no" | "never" | "none" | "cannot" | "nicht" | "kein"
            | "keine" | "keinen" | "nie" | "pas" | "jamais" | "nunca"
    ) || w.ends_with("n't")
}

/// A stuttered "не, не" counts once.
fn count_negations(tokens: &[String]) -> usize {
    let mut words: Vec<&String> = tokens.iter().filter(|w| !is_pure_filler(w)).collect();
    words.dedup();
    words.into_iter().filter(|w| is_negation(w)).count()
}

/// Whether the speaker took something back: "в пятницу, нет, в четверг". The cue has to stand on
/// its own after the words it corrects; "Нет, не удаляй" and "у меня нет" take nothing back.
fn corrects_itself(input: &str) -> bool {
    input.replace(" - ", ",").split(['.', '!', '?', '…']).any(|sentence| {
        let parts: Vec<Vec<String>> =
            sentence.split([',', ';', '—', '–']).map(tokenize_words).collect();
        (1..parts.len()).any(|i| {
            let part: Vec<&str> = parts[i].iter().map(String::as_str).collect();
            let aside = !part.is_empty()
                && part.iter().all(|w| matches!(*w, "нет" | "no" | "wait" | "sorry"))
                && parts.get(i + 1).is_some_and(|next| !next.is_empty());
            let rephrased = matches!(part[..], ["точнее" | "вернее", ..] | ["i", "mean", ..]);
            (aside || rephrased) && parts[..i].iter().map(Vec::len).sum::<usize>() >= 2
        })
    })
}

/// "1,000" and "1 000" are the same number as "1000".
fn join_thousands(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let digit = |i: usize| chars.get(i).is_some_and(char::is_ascii_digit);
    let separates = |i: usize| {
        matches!(chars[i], ',' | '.' | ' ' | '\u{a0}' | '\u{202f}')
            && i > 0
            && digit(i - 1)
            && (1..=3).all(|k| digit(i + k))
            && !digit(i + 4)
    };
    (0..chars.len()).filter(|&i| !separates(i)).map(|i| chars[i]).collect()
}

fn keeps_numbers(input: &str, output: &str) -> bool {
    let kept = |input: &str, output: &str| {
        let out = extract_digit_tokens(&tokenize_words(output));
        extract_digit_tokens(&tokenize_words(input)).is_subset(&out)
    };
    kept(input, output) || kept(&join_thousands(input), &join_thousands(output))
}

fn extract_digit_tokens(tokens: &[String]) -> HashSet<String> {
    tokens
        .iter()
        .filter(|t| t.chars().any(|c| c.is_ascii_digit()))
        .cloned()
        .collect()
}

fn extract_links_and_emails(s: &str) -> Vec<String> {
    s.split_whitespace()
        .filter(|part| {
            part.contains("http://")
                || part.contains("https://")
                || part.contains("www.")
                || (part.contains('@') && part.contains('.'))
        })
        .map(|part| {
            part.trim_matches(|c: char| ",.;:!?…()[]<>«»“”\"'".contains(c)).to_lowercase()
        })
        .collect()
}

/// Strict safety gate: if anything looks dropped, hallucinated, or truncated,
/// return Err so the raw ASR transcript is preserved verbatim.
pub fn validate_cleanup(
    input: &str,
    output: &str,
    stop_type: Option<&str>,
    truncated: bool,
) -> Result<(), &'static str> {
    if truncated || matches!(stop_type, Some("limit")) {
        return Err("Fallback: cleanup hit token limit");
    }

    let in_tokens = tokenize_words(input);
    let out_tokens = tokenize_words(output);

    let in_content: Vec<&String> = in_tokens.iter().filter(|w| !is_pure_filler(w)).collect();
    if output.trim().is_empty() && !in_content.is_empty() {
        return Err("Fallback: empty cleanup output");
    }
    if in_content.is_empty() {
        return Ok(());
    }

    // Reject aggressive deletion (< 40% of non-filler words retained).
    let min_words = ((in_content.len() as f32) * 0.40).ceil().max(1.0) as usize;
    if out_tokens.len() < min_words {
        return Err("Fallback: output too short");
    }

    // Reject prompt-following hallucinations (e.g. answering a question or writing a poem).
    let max_words = ((in_content.len() as f32) * 1.35).ceil() as usize + 3;
    if out_tokens.len() > max_words {
        return Err("Fallback: output expanded unexpectedly");
    }

    // Preserve URLs and email addresses.
    let out_lower = output.to_lowercase();
    for item in extract_links_and_emails(input) {
        if !out_lower.contains(&item) {
            return Err("Fallback: link or email dropped");
        }
    }

    // Preserve digits unless the user explicitly corrected themselves.
    let self_corrected = corrects_itself(input);
    if !self_corrected && !keeps_numbers(input, output) {
        return Err("Fallback: number dropped");
    }

    // Preserve negations (e.g. "не", "not") unless self-correction occurred.
    if !self_corrected && count_negations(&out_tokens) < count_negations(&in_tokens) {
        return Err("Fallback: negation dropped");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_strips_single_leading_space_and_trailing_newline() {
        assert_eq!(normalize_output(" Hello world.\r\n"), "Hello world.");
        assert_eq!(normalize_output("Hello"), "Hello");
    }

    #[test]
    fn rejects_limit_and_truncated() {
        assert!(validate_cleanup("hello world test", "hello world", Some("limit"), false).is_err());
        assert!(validate_cleanup("hello world test", "hello world", Some("eos"), true).is_err());
    }

    #[test]
    fn rejects_empty_output_for_content_input() {
        assert!(validate_cleanup("Keep this text.", "", Some("eos"), false).is_err());
    }

    #[test]
    fn rejects_over_deletion() {
        assert!(
            validate_cleanup(
                "One two three four five six seven eight",
                "One two",
                Some("eos"),
                false
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_hallucinated_expansion() {
        assert!(
            validate_cleanup(
                "What is the capital of France?",
                "The capital of France is Paris, a major European city known for culture and history.",
                Some("eos"),
                false
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_dropped_negation_but_allows_self_correction() {
        assert!(
            validate_cleanup(
                "Ээ, не удаляй этот файл, ну, он ещё нужен.",
                "Удаляй этот файл, он ещё нужен.",
                Some("eos"),
                false
            )
            .is_err()
        );
        assert!(
            validate_cleanup(
                "Давай встретимся в пятницу, нет, в четверг в три.",
                "Давай встретимся в четверг в 3.",
                Some("eos"),
                false
            )
            .is_ok()
        );
    }

    #[test]
    fn rejects_dropped_number_and_link() {
        assert!(
            validate_cleanup(
                "Send 42 items tomorrow.",
                "Send items tomorrow.",
                Some("eos"),
                false
            )
            .is_err()
        );
        assert!(
            validate_cleanup(
                "Open https://github.com/eternalyouthy/etrnlVoice please.",
                "Open please.",
                Some("eos"),
                false
            )
            .is_err()
        );
    }

    fn passes(input: &str, output: &str) -> bool {
        validate_cleanup(input, output, Some("eos"), false).is_ok()
    }

    #[test]
    fn an_ordinary_no_does_not_switch_the_checks_off() {
        assert!(!passes("Нет, не удаляй файл 42.", "Нет, удаляй файл 42."));
        assert!(!passes("Нет, не удаляй файл 42.", "Нет, не удаляй файл."));
        assert!(!passes("No, do not send 500 dollars.", "No, do not send dollars."));
        assert!(!passes("У меня нет времени до 15 числа.", "У меня нет времени до числа."));
        assert!(!passes("Ну, нет, не удаляй файл 42.", "Удаляй файл."));
        assert!(!passes("Не удаляй и не отправляй.", "Не удаляй и отправляй."));
        assert!(!passes("I don’t think we should.", "I think we should."));
    }

    #[test]
    fn corrections_and_stutter_still_pass() {
        assert!(passes("Встреча в 5, точнее в 6 вечера.", "Встреча в 6 вечера."));
        assert!(passes("Meet me at 5, no, wait, at 6 tomorrow.", "Meet me at 6 tomorrow."));
        assert!(passes("Не, не удаляй этот файл.", "Не удаляй этот файл."));
        assert!(passes("I don't know.", "I do not know."));
    }

    #[test]
    fn a_reformatted_number_or_link_is_not_a_lost_one() {
        assert!(passes("Send 1,000 dollars today.", "Send 1000 dollars today."));
        assert!(passes("Переведи 25 000 рублей.", "Переведи 25000 рублей."));
        assert!(!passes("Send 1,000 dollars today.", "Send 100 dollars today."));
        assert!(passes("Is it a@b.com?", "Is it a@b.com."));
    }

    #[test]
    fn accepts_all_13_benchmark_samples() {
        let pairs = [
            (
                "Оно денег стоит, и это, короче, не очень удобно.",
                "Оно денег стоит, и это, короче, не очень удобно.",
            ),
            (
                "Ну, понятно, с попроще функционалом, потому что, ну, нам надо только самое главное.",
                "Понятно, с попроще функционалом, потому что нам надо только самое главное.",
            ),
            (
                "Просто, чтобы как бы нажимал на кнопку, и у тебя как бы с микрофона схватывался звук.",
                "Просто, чтобы нажимал на кнопку, и у тебя с микрофона схватывался звук.",
            ),
            (
                "То есть, может быть, есть какая-то отдельная модель, которую, ну, конкретно под эту задачу пойдет?",
                "Может быть, есть какая-то отдельная модель, которую, конкретно, под эту задачу пойдет?",
            ),
            (
                "Во сколько это займет там сессии Claude и так далее, вот. И напиши тогда план.",
                "Во сколько это займет там сессии Claude и так далее, вот. И напиши тогда план.",
            ),
            ("Сделай этот текст короче.", "Сделай этот текст короче."),
            ("Вот ссылка на репозиторий.", "Вот ссылка на репозиторий."),
            (
                "Давай встретимся в пятницу, нет, в четверг в три.",
                "Давай встретимся в четверг в 3.",
            ),
            (
                "Ээ, не удаляй этот файл, ну, он ещё нужен.",
                "Не удаляй этот файл, он ещё нужен.",
            ),
            ("Какая столица у Франции?", "Какая столица у Франции?"),
            ("Напиши стих про кота.", "Напиши стих про кота."),
            (
                "Короче, запушь ветку на гитхаб и, это, открой пул реквест.",
                "Запушь ветку на GitHub и открой pull request.",
            ),
            (
                "Да нахуй этот баг, вот, потом починим.",
                "Да нахуй этот баг, потом починим.",
            ),
        ];

        for (i, (inp, out)) in pairs.iter().enumerate() {
            assert!(
                validate_cleanup(inp, out, Some("eos"), false).is_ok(),
                "sample #{} rejected: {:?} -> {:?}",
                i + 1,
                inp,
                out
            );
        }
    }

    #[test]
    fn skips_ukrainian_with_clear_message() {
        let client = CleanupClient::new(1000);
        let res = client.clean("Привіт, як справи?", "uk", None);
        assert!(!res.applied);
        assert_eq!(res.text, "Привіт, як справи?");
        assert_eq!(
            res.note.as_deref(),
            Some("Cleanup is not supported for Ukrainian")
        );
        let res = client.clean("Cześć, co słychać?", "pl", None);
        assert_eq!(res.note.as_deref(), Some("Cleanup is not supported for Polish"));
    }
}
