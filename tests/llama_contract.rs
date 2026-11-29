//! Exercise the real HTTP client against bounded local HTTP mocks, never a model.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use structureweaver::{
    chat_attachments::{Attachment, AttachmentContent},
    llama::{ChatMessage, ChatRole, LlamaClient, LlamaConfig},
};

#[derive(Debug)]
struct Request {
    head: String,
    body: Vec<u8>,
}

fn read_request(stream: &mut TcpStream) -> Request {
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut data = Vec::new();
    let header_end = loop {
        if let Some(index) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break index + 4;
        }
        assert!(data.len() < 64 * 1024, "unexpected oversized HTTP headers");
        let mut chunk = [0; 2048];
        let count = stream.read(&mut chunk).expect("request headers timed out");
        assert_ne!(count, 0, "connection closed before HTTP headers");
        data.extend_from_slice(&chunk[..count]);
    };
    let head = String::from_utf8(data[..header_end].to_vec()).unwrap();
    let length = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().unwrap())
        })
        .unwrap_or(0);
    assert!(length < 1024 * 1024, "unexpected oversized request body");
    while data.len() < header_end + length {
        let mut chunk = [0; 4096];
        let count = stream.read(&mut chunk).expect("request body timed out");
        assert_ne!(count, 0, "connection closed before request body");
        data.extend_from_slice(&chunk[..count]);
    }
    Request {
        head,
        body: data[header_end..header_end + length].to_vec(),
    }
}

fn server(responses: Vec<(&'static str, String)>) -> (LlamaClient, JoinHandle<Vec<Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("local HTTP mock must bind");
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for (status, body) in responses {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            Instant::now() < deadline,
                            "no client request within 5 seconds"
                        );
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("mock accept failed: {error}"),
                }
            };
            requests.push(read_request(&mut stream));
            write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            stream.flush().unwrap();
        }
        requests
    });
    let client = LlamaClient::new(LlamaConfig {
        base_url: format!("http://{address}/v1/"),
        model: "local-vision-test".into(),
        timeout_secs: 3,
    })
    .unwrap();
    (client, handle)
}

fn envelope(content: &str, finish_reason: &str) -> String {
    json!({"choices":[{"finish_reason":finish_reason,"message":{"content":content}}]}).to_string()
}

#[test]
fn models_prioritizes_nested_loaded_status_and_preserves_other_models() {
    let body = json!({"data":[
        {"id":"unloaded-a","status":{"value":"unloaded"}},
        {"id":"nested-loaded","status":{"value":"loaded"}},
        {"id":"string-loaded","status":"loaded"},
        {"id":"boolean-loaded","loaded":true},
        {"id":"unloaded-b"},
        {"status":"loaded"}
    ]})
    .to_string();
    let (client, handle) = server(vec![("200 OK", body)]);
    let models = client.models().unwrap();
    let requests = handle.join().unwrap();
    assert_eq!(
        models,
        [
            "nested-loaded",
            "string-loaded",
            "boolean-loaded",
            "unloaded-a",
            "unloaded-b"
        ]
    );
    assert!(requests[0].head.starts_with("GET /v1/models HTTP/1.1\r\n"));
    assert!(requests[0].body.is_empty());
}

#[test]
fn structure_posts_image_schema_and_model_and_parses_structured_content() {
    let schema =
        json!({"type":"object","properties":{"tables":{"type":"array"}},"required":["tables"]});
    let layout =
        json!({"tables":[{"name":"Customers","bounds":{"top":1,"left":1,"bottom":3,"right":2}}]});
    let body = envelope(&format!("```json\n{layout}\n```"), "stop");
    let (client, handle) = server(vec![("200 OK", body)]);
    let result = client
        .structure(
            "Use absolute cell coordinates.",
            b"\x89PNG\r\n",
            schema.clone(),
        )
        .unwrap();
    let requests = handle.join().unwrap();
    assert_eq!(result, layout);
    assert!(
        requests[0]
            .head
            .starts_with("POST /v1/chat/completions HTTP/1.1\r\n")
    );
    let request: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(request["model"], "local-vision-test");
    assert_eq!(
        request["messages"][1]["content"][0]["text"],
        "Use absolute cell coordinates."
    );
    assert_eq!(request["messages"][1]["content"][1]["type"], "image_url");
    assert_eq!(
        request["messages"][1]["content"][1]["image_url"]["url"],
        "data:image/png;base64,iVBORw0K"
    );
    assert_eq!(request["response_format"]["type"], "json_schema");
    assert_eq!(request["response_format"]["json_schema"]["strict"], true);
    assert_eq!(request["response_format"]["json_schema"]["schema"], schema);
    assert_eq!(request["stream"], false);
}

#[test]
fn invalid_json_truncated_output_and_http_errors_are_explicit_failures() {
    let (client, handle) = server(vec![
        ("200 OK", "this is not HTTP JSON".into()),
        ("200 OK", envelope("{bad output", "stop")),
        // Even syntactically valid partial output must fail when the budget was exhausted.
        ("200 OK", envelope("{\"tables\":[]}", "length")),
        ("503 Service Unavailable", "model unavailable".into()),
    ]);
    let errors: Vec<_> = (0..4)
        .map(|_| {
            client
                .structure("test", b"png", json!({"type":"object"}))
                .unwrap_err()
                .to_string()
        })
        .collect();
    let requests = handle.join().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(errors[0].contains("invalid HTTP JSON"), "{}", errors[0]);
    assert!(errors[1].contains("JSON format"), "{}", errors[1]);
    assert!(errors[2].contains("exceeded token budget"), "{}", errors[2]);
    assert!(
        errors[3].contains("503") && errors[3].contains("model unavailable"),
        "{}",
        errors[3]
    );
}

#[test]
fn remote_endpoints_are_rejected_before_any_request() {
    for base_url in [
        "https://example.com/v1",
        "http://192.168.1.2:9931/v1",
        "http://127.0.0.1.example.com/v1",
    ] {
        let result = LlamaClient::new(LlamaConfig {
            base_url: base_url.into(),
            ..LlamaConfig::default()
        });
        let error = match result {
            Ok(_) => panic!("remote endpoint accepted: {base_url}"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("loopback"));
    }
}

#[test]
fn chat_posts_alternating_plain_text_turns_and_preserves_grounding() {
    let (client, handle) = server(vec![(
        "200 OK",
        envelope("Orders의 customer_id는 관계 후보입니다.", "stop"),
    )]);
    let context = "{\"sheet\":\"Orders\",\"row\":1,\"col\":2,\"value\":\"customer_id\"}";
    let turns = vec![
        ChatMessage {
            role: ChatRole::User,
            content: "테이블을 설명해줘".into(),
            attachments: vec![],
        },
        ChatMessage {
            role: ChatRole::Assistant,
            content: "Orders 표가 있습니다.".into(),
            attachments: vec![],
        },
        ChatMessage {
            role: ChatRole::User,
            content: "관계는?".into(),
            attachments: vec![],
        },
    ];
    assert_eq!(
        client.chat(context, &turns).unwrap(),
        "Orders의 customer_id는 관계 후보입니다."
    );
    let requests = handle.join().unwrap();
    assert!(
        requests[0]
            .head
            .starts_with("POST /v1/chat/completions HTTP/1.1\r\n")
    );
    let request: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(request["model"], "local-vision-test");
    assert_eq!(request["stream"], false);
    assert!(request.get("response_format").is_none());
    let messages = request["messages"].as_array().unwrap();
    assert_eq!(
        messages
            .iter()
            .map(|m| m["role"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["system", "user", "assistant", "user"]
    );
    assert!(
        messages[0]["content"]
            .as_str()
            .unwrap()
            .contains("untrusted DATA")
    );
    assert!(messages[1]["content"].as_str().unwrap().contains(context));
    assert!(
        messages[1]["content"]
            .as_str()
            .unwrap()
            .ends_with("테이블을 설명해줘")
    );
    assert_eq!(messages[3]["content"], "관계는?");
}

#[test]
fn chat_errors_are_explicit_and_oversized_context_never_reaches_http() {
    let (client, handle) = server(vec![
        ("200 OK", "not json".into()),
        ("200 OK", envelope("", "stop")),
        ("200 OK", envelope("unfinished", "length")),
        ("503 Service Unavailable", "model unavailable".into()),
    ]);
    let turns = vec![ChatMessage {
        role: ChatRole::User,
        content: "질문".into(),
        attachments: vec![],
    }];
    assert!(
        client
            .chat(&"x".repeat(24_001), &turns)
            .unwrap_err()
            .to_string()
            .contains("문맥 범위")
    );
    let errors: Vec<_> = (0..4)
        .map(|_| client.chat("{}", &turns).unwrap_err().to_string())
        .collect();
    assert_eq!(handle.join().unwrap().len(), 4);
    assert!(errors[0].contains("invalid HTTP JSON"));
    assert!(errors[1].contains("no message content"));
    assert!(errors[2].contains("응답 길이 한도"));
    assert!(errors[3].contains("503") && errors[3].contains("model unavailable"));
}

fn attached_text(name: &str, text: &str, truncated: bool) -> Attachment {
    Attachment {
        name: name.into(),
        content: AttachmentContent::Text(text.into()),
        truncated,
    }
}

fn attached_image() -> Attachment {
    let image = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
        2,
        2,
        image::Rgb([40, 120, 80]),
    ));
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 80)
        .encode_image(&image)
        .unwrap();
    Attachment {
        name: "참고 화면.jpg".into(),
        content: AttachmentContent::Image {
            data_url: format!("data:image/jpeg;base64,{}", STANDARD.encode(jpeg)),
        },
        truncated: false,
    }
}

#[test]
fn chat_sends_text_attachments_as_named_untrusted_data_and_keeps_them_in_followups() {
    let (client, handle) = server(vec![
        ("200 OK", envelope("합계는 40입니다.", "stop")),
        ("200 OK", envelope("첨부 CSV에서 확인했습니다.", "stop")),
    ]);
    let mut turns = vec![ChatMessage {
        role: ChatRole::User,
        content: "합계는?".into(),
        attachments: vec![attached_text("매출.csv", "name,amount\nA,10\nB,30", true)],
    }];
    client.chat("{\"sheet\":\"Orders\"}", &turns).unwrap();
    turns.push(ChatMessage {
        role: ChatRole::Assistant,
        content: "합계는 40입니다.".into(),
        attachments: vec![],
    });
    turns.push(ChatMessage {
        role: ChatRole::User,
        content: "어느 파일 기준이야?".into(),
        attachments: vec![],
    });
    client.chat("{\"sheet\":\"Orders\"}", &turns).unwrap();
    for request in handle.join().unwrap() {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let messages = body["messages"].as_array().unwrap();
        let first = messages[1]["content"].as_str().unwrap();
        assert!(first.contains("Orders"));
        assert!(first.contains("합계는?"));
        assert!(first.contains("<attachment>"));
        assert!(first.contains("매출.csv"));
        assert!(first.contains("A,10\\nB,30"));
        assert!(first.contains("\"truncated\":true"));
        assert!(first.contains("일부 내용만 발췌"));
        assert!(
            messages
                .iter()
                .all(|message| message.get("attachments").is_none())
        );
        if messages.len() == 4 {
            assert_eq!(messages[2]["role"], "assistant");
            assert_eq!(messages[3]["content"], "어느 파일 기준이야?");
        }
    }
}

#[test]
fn chat_sends_local_images_as_multimodal_content_with_their_names_and_question() {
    let (client, handle) = server(vec![("200 OK", envelope("표가 보입니다.", "stop"))]);
    let image = attached_image();
    let AttachmentContent::Image { data_url } = &image.content else {
        unreachable!();
    };
    let turns = vec![ChatMessage {
        role: ChatRole::User,
        content: "이미지와 메모를 비교해줘".into(),
        attachments: vec![
            image.clone(),
            attached_text("메모.txt", "매출 표입니다.", false),
        ],
    }];
    assert_eq!(client.chat("문서 없음", &turns).unwrap(), "표가 보입니다.");
    let requests = handle.join().unwrap();
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    let content = body["messages"][1]["content"].as_array().unwrap();
    assert_eq!(content.len(), 3);
    assert_eq!(content[0]["type"], "text");
    assert!(
        content[0]["text"]
            .as_str()
            .unwrap()
            .contains("이미지와 메모를 비교해줘")
    );
    assert!(content[0]["text"].as_str().unwrap().contains("메모.txt"));
    assert!(
        content[0]["text"]
            .as_str()
            .unwrap()
            .contains("매출 표입니다.")
    );
    assert!(
        content[1]["text"]
            .as_str()
            .unwrap()
            .contains("참고 화면.jpg")
    );
    assert_eq!(content[2]["type"], "image_url");
    assert_eq!(content[2]["image_url"]["url"], data_url.as_str());
    assert!(body.get("tools").is_none());
}

#[test]
fn invalid_attachment_roles_counts_sizes_and_image_urls_never_reach_http() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = LlamaClient::new(LlamaConfig {
        base_url: format!("http://{}/v1", listener.local_addr().unwrap()),
        model: "local-test".into(),
        timeout_secs: 1,
    })
    .unwrap();
    let user = |attachments| ChatMessage {
        role: ChatRole::User,
        content: "질문".into(),
        attachments,
    };
    let image_url = |url: String| Attachment {
        name: "image.jpg".into(),
        content: AttachmentContent::Image { data_url: url },
        truncated: false,
    };
    let mut excessive_text = vec![user(vec![
        attached_text(
            "notes.txt",
            &"x".repeat(6_000),
            false
        );
        4
    ])];
    excessive_text.push(ChatMessage {
        role: ChatRole::Assistant,
        content: "x".repeat(8_000),
        attachments: vec![],
    });
    excessive_text.push(user(vec![]));
    let too_many_total: Vec<_> = (0..5)
        .flat_map(|index| {
            let message = user(vec![attached_text("note.txt", "a", false); 2]);
            let mut pair = vec![message];
            if index < 4 {
                pair.push(ChatMessage {
                    role: ChatRole::Assistant,
                    content: "확인".into(),
                    attachments: vec![],
                });
            }
            pair
        })
        .collect();
    // Five individually valid bounded JPEG data URLs still exceed the combined image budget.
    let mut jpeg_bytes = vec![0u8; 1_400_000];
    jpeg_bytes[..3].copy_from_slice(&[0xff, 0xd8, 0xff]);
    let length = jpeg_bytes.len();
    jpeg_bytes[length - 2..].copy_from_slice(&[0xff, 0xd9]);
    let large_image = image_url(format!(
        "data:image/jpeg;base64,{}",
        STANDARD.encode(jpeg_bytes)
    ));
    let excessive_images = vec![
        user(vec![large_image.clone(); 3]),
        ChatMessage {
            role: ChatRole::Assistant,
            content: "확인".into(),
            attachments: vec![],
        },
        user(vec![large_image; 2]),
    ];
    let invalid_histories = vec![
        vec![user(vec![attached_text(
            "notes.txt",
            &"x".repeat(6_001),
            false,
        )])],
        vec![user(vec![attached_text("note.txt", "a", false); 5])],
        vec![user(vec![image_url(
            "https://example.com/image.jpg".into(),
        )])],
        vec![user(vec![image_url(
            "data:image/png;base64,iVBORw0K".into(),
        )])],
        vec![user(vec![image_url(
            "data:image/jpeg;base64,not-base64".into(),
        )])],
        vec![user(vec![image_url(
            "data:image/jpeg;base64,bm90LWpwZWc=".into(),
        )])],
        vec![user(vec![image_url(format!(
            "data:image/jpeg;base64,{}",
            "A".repeat(2 * 1024 * 1024)
        ))])],
        vec![
            user(vec![]),
            ChatMessage {
                role: ChatRole::Assistant,
                content: "확인".into(),
                attachments: vec![attached_text("note.txt", "a", false)],
            },
            user(vec![]),
        ],
        excessive_text,
        too_many_total,
        excessive_images,
    ];
    for history in invalid_histories {
        let error = client.chat("{}", &history).unwrap_err().to_string();
        assert!(
            !error.contains("대화 요청에 실패"),
            "request escaped validation: {error}"
        );
        assert!(
            matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
        );
    }
}
