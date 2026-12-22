use std::io;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use futures_util::stream;

use super::super::super::paste_burst::{BURST_SILENCE, BURST_WINDOW};
use super::*;

#[test]
fn a_queued_paste_read_slowly_stays_one_paste() {
    let pasted = "first\nsecond\n";
    let mut waiting = pasted.chars().count();
    let mut events = stream::iter(pasted.chars().map(|character| {
        let code = match character {
            '\n' => KeyCode::Enter,
            character => KeyCode::Char(character),
        };
        io::Result::Ok(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)))
    }));
    let mut burst = PasteBurst::new(true);
    let first = futures_util::FutureExt::now_or_never(events.next());
    let Some(Some(Ok(first))) = first else {
        panic!("the first key is ready");
    };
    burst.push(first, Instant::now());
    waiting -= 1;

    let error = drain_while(&mut events, &mut burst, || {
        std::thread::sleep(BURST_WINDOW * 2);
        let ready = waiting > 0;
        waiting = waiting.saturating_sub(1);
        ready
    });

    assert_eq!(error, None);
    burst.expire(Instant::now() + BURST_SILENCE);
    let released = std::iter::from_fn(|| burst.next_ready()).collect::<Vec<_>>();
    assert_eq!(released, vec![Event::Paste(pasted.to_owned())]);
}
