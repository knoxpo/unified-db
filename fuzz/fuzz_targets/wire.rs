#![no_main]
use db_core::wire;
use libfuzzer_sys::fuzz_target;
use std::io::Cursor;

fn decode(bytes: &[u8]) {
    if let Ok(request) = wire::read_frame::<wire::Request>(&mut Cursor::new(bytes)) {
        let expected = serde_json::to_string(&request).unwrap();
        let mut encoded = Vec::new();
        wire::write_frame(&mut encoded, &request).unwrap();
        assert!(encoded.len() <= wire::MAX_FRAME + 4);
        let decoded: wire::Request = wire::read_frame(&mut Cursor::new(encoded)).unwrap();
        assert_eq!(expected, serde_json::to_string(&decoded).unwrap());
    }
}
fuzz_target!(|data: &[u8]| {
    if data.len() > 16_384 {
        return;
    }
    decode(data);
    let mut framed = (data.len() as u32).to_be_bytes().to_vec();
    framed.extend_from_slice(data);
    decode(&framed);
});
