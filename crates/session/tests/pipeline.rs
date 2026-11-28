use std::{
    future::Future,
    task::{Context, Poll, Waker},
    time::Duration,
};

use swiftsay_core::{AudioClip, SpeechProvider};
use swiftsay_session::Session;

struct MockSpeech;
impl SpeechProvider for MockSpeech {
    type Error = ();

    async fn transcribe(&self, wav: Vec<u8>) -> Result<String, ()> {
        wav.starts_with(b"RIFF")
            .then(|| "Café — नमस्ते 🎙".to_owned())
            .ok_or(())
    }
}

#[test]
fn a_finished_clip_reaches_the_recording_target_once() {
    let microphone = AudioClip {
        wav: b"RIFF".to_vec(),
        duration: Duration::from_secs(1),
    };
    let mut session = Session::default();
    let mut target = Vec::new();
    let id = session.start().unwrap();
    assert_eq!(session.stop(), Some(id));
    let mut request = std::pin::pin!(MockSpeech.transcribe(microphone.wav));
    let Poll::Ready(Ok(text)) = request
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    else {
        panic!("mock provider should finish immediately for a captured clip")
    };
    for _ in 0..2 {
        if session.complete(id) {
            target.push(text.clone());
        }
    }
    assert_eq!(target, ["Café — नमस्ते 🎙"]);
}
