//! Live integration test for the voice -> `ai.ctl` -> TTS pipeline.
//!
//! Requires resident `ai:serve` (`ai.ctl`) and the voice daemon
//! (127.0.0.1:4100) to be running. Ignored by default: run with
//! `cargo test -p beca-ui --test streaming_live -- --ignored --nocapture`.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use beca_ui::voice::ai_client;
use beca_ui::voice::streaming::TtsOptions;

#[test]
#[ignore = "requires live ai:serve resident and voice daemon"]
fn streams_answer_from_resident_and_speaks_chunks() {
    let tts = TtsOptions {
        tts_url: "http://127.0.0.1:4100".into(),
        tts_command: String::new(),
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let seen = RefCell::new(Vec::<String>::new());

    let answer = ai_client::respond_via_ai(
        "fale sobre o mar em três frases curtas",
        &tts,
        &cancel,
        &|partial| seen.borrow_mut().push(partial.to_string()),
    )
    .expect("voice -> ai.ctl streaming failed");

    assert!(!answer.trim().is_empty(), "answer is empty");
    let updates = seen.borrow();
    assert!(updates.len() >= 2, "expected progressive UI updates");
    assert!(
        updates.last().unwrap().contains(answer.trim()),
        "last update should contain the full answer"
    );
    println!("answer: {answer}");
}
