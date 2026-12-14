//! Unit tests for `crate::route::websocket::client`.

use super::connect::validate;
use super::deflate::TRAILER;
use super::frames::protocol;
use super::handshake::Head;
use super::*;
use crate::route::Headers;

#[test]
fn deflate_answers() {
    assert_eq!(
        parse_deflate_response("permessage-deflate"),
        Some(DeflateParams::default())
    );
    assert_eq!(
        parse_deflate_response(
            "permessage-deflate; server_no_context_takeover; client_max_window_bits=10"
        ),
        Some(DeflateParams {
            server_no_context_takeover: true,
            client_max_window_bits: 10,
            ..Default::default()
        })
    );
    assert_eq!(
        parse_deflate_response("permessage-deflate;server_max_window_bits=\"9\""),
        Some(DeflateParams {
            server_max_window_bits: 9,
            ..Default::default()
        })
    );
    assert_eq!(
        parse_deflate_response("permessage-deflate; client_max_window_bits"),
        None
    );
    assert_eq!(
        parse_deflate_response("permessage-deflate; server_max_window_bits=16"),
        None
    );
    assert_eq!(parse_deflate_response("permessage-deflate; foo"), None);
    assert_eq!(
        parse_deflate_response(
            "permessage-deflate; client_no_context_takeover; client_no_context_takeover"
        ),
        None
    );
    assert_eq!(parse_deflate_response("x-webkit-deflate-frame"), None);
}

#[test]
fn request_layout() {
    let mut headers = Headers::new();
    headers.insert("x-session-id".into(), "s".into());
    headers.insert(
        "openai-beta".into(),
        " responses_websockets=2026-02-06 ".into(),
    );
    headers.insert("user-agent".into(), "ua".into());
    headers.insert("authorization".into(), "Bearer k".into());
    headers.insert("sec-websocket-key".into(), "ignored".into());
    let request = String::from_utf8(upgrade_request(
        "/v1/responses",
        "api.test",
        443,
        true,
        "a2V5",
        &headers,
        None,
    ))
    .unwrap();
    // Known names are capitalised and sort first (what Bun 1.4.4 sends for upstream's headers).
    assert_eq!(
        request,
        "GET /v1/responses HTTP/1.1\r\nHost: api.test\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Extensions: permessage-deflate; client_max_window_bits\r\nSec-WebSocket-Key: a2V5\r\nAuthorization: Bearer k\r\n\
             User-Agent: ua\r\nopenai-beta: responses_websockets=2026-02-06\r\nx-session-id: s\r\n\r\n"
    );
    let request = String::from_utf8(upgrade_request(
        "/",
        "127.0.0.2",
        8080,
        false,
        "a2V5",
        &Headers::new(),
        Some("Basic eDp5"),
    ))
    .unwrap();
    assert!(
        request.contains("Host: 127.0.0.2:8080\r\n")
            && request.contains("Authorization: Basic eDp5\r\n"),
        "{request}"
    );
    assert_eq!(
        String::from_utf8(connect_request("api.test", 443, Some("Basic eDp5"))).unwrap(),
        "CONNECT api.test:443 HTTP/1.1\r\nHost: api.test:443\r\nProxy-Connection: Keep-Alive\r\nProxy-Authorization: Basic eDp5\r\n\r\n"
    );
}

#[test]
fn upgrade_validation() {
    let key = "dGhlIHNhbXBsZSBub25jZQ==";
    assert_eq!(accept_key(key), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    let head = |status: u16, extra: &[(&str, &str)]| Head {
        status,
        reason: String::new(),
        headers: [
            ("Upgrade", "websocket"),
            ("Connection", "Upgrade"),
            ("Sec-WebSocket-Accept", "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="),
        ]
        .iter()
        .chain(extra)
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect(),
    };
    assert_eq!(validate(&head(101, &[]), key), Ok(None));
    assert_eq!(
        validate(
            &head(101, &[("sec-websocket-extensions", "permessage-deflate")]),
            key
        ),
        Ok(Some(DeflateParams::default()))
    );
    assert_eq!(
        validate(&head(403, &[]), key),
        Err("Expected 101 status code: 403".into())
    );
    assert_eq!(
        validate(&head(101, &[("Sec-WebSocket-Extensions", "foo")]), key),
        Err("Unsupported websocket extension".into())
    );
    assert_eq!(
        validate(
            &head(
                101,
                &[
                    ("Sec-WebSocket-Extensions", "permessage-deflate"),
                    ("Sec-WebSocket-Extensions", "permessage-deflate")
                ]
            ),
            key
        ),
        Err("Unsupported websocket extension".into())
    );
    assert_eq!(
        validate(&head(101, &[("Sec-WebSocket-Protocol", "x")]), key),
        Err("Mismatch client protocol".into())
    );
    assert_eq!(
        validate(&head(101, &[]), "b3RoZXIga2V5IHZhbHVlIQ=="),
        Err("Mismatch websocket accept header".into())
    );
}

fn server_frame(opcode: u8, rsv1: bool, fin: bool, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![if fin { 0x80 } else { 0 } | if rsv1 { 0x40 } else { 0 } | opcode];
    if payload.len() < 126 {
        out.push(payload.len() as u8);
    } else {
        out.push(126);
        out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    }
    out.extend_from_slice(payload);
    out
}

/// The server side of permessage-deflate (what a server sends).
fn server_compress(stream: &mut flate2::Compress, text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() + 64);
    stream
        .compress_vec(text.as_bytes(), &mut out, flate2::FlushCompress::Sync)
        .unwrap();
    assert!(out.ends_with(&TRAILER));
    out.truncate(out.len() - 4);
    out
}

#[test]
fn inflates_compressed_messages_with_context_takeover() {
    let mut server = flate2::Compress::new(flate2::Compression::default(), false);
    let text = "{\"type\":\"response.output_text.delta\",\"delta\":\"hello hello hello\"}";
    let mut bytes = server_frame(OP_TEXT, true, true, &server_compress(&mut server, text));
    // The second message reuses the window (context takeover) and is split over two frames.
    let second = server_compress(&mut server, text);
    bytes.extend(server_frame(OP_TEXT, true, false, &second[..3]));
    bytes.extend(server_frame(OP_PING, false, true, b"p"));
    bytes.extend(server_frame(OP_CONTINUATION, false, true, &second[3..]));
    bytes.extend(server_frame(OP_TEXT, false, true, b"plain"));
    let mut reader = Reader::new(bytes, Some(DeflateParams::default()));
    assert_eq!(reader.next_message(), Ok(Some(Inbound::Text(text.into()))));
    assert_eq!(
        reader.next_message(),
        Ok(Some(Inbound::Ping(b"p".to_vec())))
    );
    assert_eq!(reader.next_message(), Ok(Some(Inbound::Text(text.into()))));
    assert_eq!(
        reader.next_message(),
        Ok(Some(Inbound::Text("plain".into())))
    );
    assert_eq!(reader.next_message(), Ok(None));
}

#[test]
fn rejects_rsv1_without_negotiation_and_bad_data() {
    let mut reader = Reader::new(server_frame(OP_TEXT, true, true, b"xx"), None);
    assert_eq!(
        reader.next_message().unwrap_err().message,
        "Protocol error - RSV1 must be clear"
    );
    let mut reader = Reader::new(
        server_frame(OP_TEXT, true, true, &[0xff, 0xff, 0xff]),
        Some(DeflateParams::default()),
    );
    assert_eq!(
        reader.next_message().unwrap_err(),
        protocol("Invalid compressed data", Some(1007))
    );
    let mut reader = Reader::new(
        server_frame(OP_CLOSE, false, true, &[0x03, 0xe8, b'o', b'k']),
        None,
    );
    assert_eq!(
        reader.next_message(),
        Ok(Some(Inbound::Close(1000, "ok".into())))
    );
    let mut reader = Reader::new(server_frame(OP_CLOSE, false, true, &[]), None);
    assert_eq!(
        reader.next_message(),
        Ok(Some(Inbound::Close(1005, String::new())))
    );
}

#[test]
fn compresses_large_messages_round_trip() {
    let params = DeflateParams {
        client_max_window_bits: 10,
        client_no_context_takeover: true,
        ..Default::default()
    };
    let mut deflate = Compressor::new(params);
    let text = "x".repeat(5000) + &"response.create ".repeat(100);
    let compressed = deflate.compress(text.as_bytes()).unwrap();
    assert!(compressed.len() < text.len() / 10 && !compressed.ends_with(&TRAILER));
    // A server inflating with the negotiated window (no context takeover: a fresh inflater per message).
    for _ in 0..2 {
        let mut data = compressed.clone();
        data.extend_from_slice(&TRAILER);
        let mut inflate = flate2::Decompress::new_with_window_bits(false, 10);
        let mut out = Vec::with_capacity(text.len() + 16);
        inflate
            .decompress_vec(&data, &mut out, flate2::FlushDecompress::Sync)
            .unwrap();
        assert_eq!(out, text.as_bytes());
    }
    assert_eq!(deflate.compress(text.as_bytes()).unwrap(), compressed);
}
