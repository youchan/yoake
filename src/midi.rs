//! MIDIメッセージの受け取りと、音のスレッドへの受け渡し。

use midir::{Ignore, MidiInput, MidiInputConnection};
use rtrb::{Consumer, RingBuffer};

pub type Message = [u8; 3];

pub const QUEUE_LEN: usize = 256;

/// 開いているMIDI入力。捨てると接続が閉じる。
pub struct Inputs {
    _connections: Vec<MidiInputConnection<()>>,
    pub names: Vec<String>,
}

/// つながっている全MIDI入力を開く。1つも無くても、開けなくてもエラーにはしない。
pub fn open_all() -> (Inputs, Vec<Consumer<Message>>) {
    let mut connections = Vec::new();
    let mut queues = Vec::new();
    let mut names = Vec::new();

    let ports = match MidiInput::new("yoake") {
        Ok(input) => input.ports(),
        Err(e) => {
            eprintln!("注意: MIDIを使えません: {e}");
            Vec::new()
        }
    };
    for port in &ports {
        let Ok(mut input) = MidiInput::new("yoake") else {
            continue;
        };
        input.ignore(Ignore::All);
        let Ok(name) = input.port_name(port) else {
            continue;
        };
        if name.contains("Midi Through") {
            continue;
        }
        let (mut tx, rx) = RingBuffer::new(QUEUE_LEN);
        let on_message = move |_time, data: &[u8], _: &mut ()| {
            if let Some(m) = parse(data) {
                let _ = tx.push(m);
            }
        };
        match input.connect(port, "in", on_message, ()) {
            Ok(connection) => {
                println!("MIDI入力: {name}");
                connections.push(connection);
                queues.push(rx);
                names.push(name);
            }
            Err(e) => eprintln!("注意: MIDI入力 {name} を開けません: {e}"),
        }
    }
    if connections.is_empty() {
        println!("MIDI入力: なし (つないでから r を入力すると使えます)");
    }
    (
        Inputs {
            _connections: connections,
            names,
        },
        queues,
    )
}

/// チャンネルメッセージだけを通す。
fn parse(data: &[u8]) -> Option<Message> {
    let status = *data.first()?;
    let len = match status & 0xF0 {
        0x80 | 0x90 | 0xA0 | 0xB0 | 0xE0 => 3,
        0xC0 | 0xD0 => 2,
        _ => return None,
    };
    let body = data.get(..len)?;
    let mut message = [0; 3];
    message[..len].copy_from_slice(body);
    Some(message)
}

pub fn note_on(key: u8) -> Message {
    [0x90, key, 100]
}

pub fn note_off(key: u8) -> Message {
    [0x80, key, 0]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_messages_pass_and_the_rest_is_dropped() {
        assert_eq!(parse(&[0x93, 60, 1]), Some([0x93, 60, 1]));
        assert_eq!(parse(&[0xC0, 5]), Some([0xC0, 5, 0]));
        assert_eq!(parse(&[0xF8]), None);
        assert_eq!(parse(&[0xF0, 1, 0xF7]), None);
        assert_eq!(parse(&[0x90, 60]), None);
        assert_eq!(parse(&[]), None);
    }
}
