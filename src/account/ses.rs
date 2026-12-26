//! Amazon SES: the request that hands it one mail (API v2, `SendEmail`),
//! signed with Signature Version 4, and what its answer means. Every mail of
//! the server goes this way while `SES_REGION` is set
//! ([`crate::base::config::MailConfig`]).
//!
//! No address is in an error or a log line from here: SES's own words can
//! hold one, so only the status, the error's name and the request's id are
//! kept.

use std::process::ExitCode;
use std::time::Duration;

use anyhow::anyhow;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use bytes::Bytes;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use time::{OffsetDateTime, UtcOffset};

use super::mail::{AppCodeWords, CopySent, Mailer, NotSent, Outgoing};
use crate::base::config::{Config, MailConfig, SesConfig};
use crate::base::crypto::hex;
use crate::uptime::keys::hmac_sha256;

const PATH: &str = "/v2/email/outbound-emails";
const JSON: &str = "application/json";
/// How long a mail waits for its second try.
const PAUSE: Duration = Duration::from_millis(500);

/// Hands `mail` to SES. When SES says that it cannot take it now (too many
/// at once, by the status or by the error's name, or a failure of its own),
/// it gets one more try, as Amazon's own programs do.
pub(super) async fn send(http: &reqwest::Client, ses: &SesConfig, mail: &Outgoing<'_>) -> Result<(), NotSent> {
    let body = Bytes::from(request(&ses.from, mail).to_string());
    let mut answer = ask(http, ses, mail.timeout, &body).await?;
    if matches!(answer.status().as_u16(), 429 | 500 | 503) || error_name(&answer) == "ThrottlingException" {
        tokio::time::sleep(PAUSE).await;
        answer = ask(http, ses, mail.timeout, &body).await?;
    }
    let status = answer.status();
    if status.is_success() {
        return Ok(());
    }
    let name = error_name(&answer);
    let id = plain(header(&answer, "x-amzn-requestid"));
    Err(NotSent {
        // With 500 and 503 SES says that it failed. Another `5xx` comes from
        // a machine in between, perhaps after SES took the mail.
        unclear: status.is_server_error() && !matches!(status.as_u16(), 500 | 503),
        error: anyhow!("Amazon SES did not take the mail: {status}, error `{name}`, request `{id}`"),
    })
}

/// One request with `body`, signed for now: a signature holds for about five
/// minutes.
async fn ask(
    http: &reqwest::Client,
    ses: &SesConfig,
    timeout: Duration,
    body: &Bytes,
) -> Result<reqwest::Response, NotSent> {
    let (date, authorization) = sign(ses, body, OffsetDateTime::now_utc());
    http.post(format!("{}{PATH}", ses.endpoint))
        .timeout(timeout)
        .header("content-type", JSON)
        .header("x-amz-date", date)
        .header("authorization", authorization)
        .body(body.clone())
        .send()
        .await
        // Without a connection no mail went. Whatever broke later may have
        // come after SES took it.
        .map_err(|error| NotSent {
            unclear: !error.is_connect(),
            error: anyhow::Error::new(error).context("no answer from Amazon SES"),
        })
}

fn header<'a>(answer: &'a reqwest::Response, name: &str) -> &'a str {
    answer.headers().get(name).and_then(|value| value.to_str().ok()).unwrap_or_default()
}

/// What SES calls its refusal. The name comes first:
/// "BadRequestException:http://…".
fn error_name(answer: &reqwest::Response) -> String {
    plain(header(answer, "x-amzn-errortype").split(':').next().unwrap_or_default())
}

/// The first 64 letters, digits, dots, underscores and hyphens of a header.
fn plain(header: &str) -> String {
    header.chars().filter(|c| c.is_ascii_alphanumeric() || "._-".contains(*c)).take(64).collect()
}

/// The JSON that asks SES to send `mail`.
fn request(from: &str, mail: &Outgoing<'_>) -> Value {
    let utf8 = |text: &str| json!({ "Data": text, "Charset": "UTF-8" });
    let content = if let Some(attached) = &mail.attached {
        json!({ "Raw": { "Data": BASE64.encode(with_mail_attached(from, mail, attached.raw)) } })
    } else {
        let mut body = json!({ "Text": utf8(mail.text) });
        if let Some(html) = mail.html {
            body["Html"] = utf8(html);
        }
        json!({ "Simple": { "Subject": utf8(mail.subject), "Body": body } })
    };
    json!({ "FromEmailAddress": from, "Destination": { "ToAddresses": [mail.to] }, "Content": content })
}

/// The `x-amz-date` and `authorization` headers of a request with `body`.
fn sign(ses: &SesConfig, body: &[u8], now: OffsetDateTime) -> (String, String) {
    let now = now.to_offset(UtcOffset::UTC);
    let day = format!("{:04}{:02}{:02}", now.year(), u8::from(now.month()), now.day());
    let date = format!("{day}T{:02}{:02}{:02}Z", now.hour(), now.minute(), now.second());
    let host = ses.endpoint.split_once("://").map_or(ses.endpoint.as_str(), |(_, host)| host);
    let signed = "content-type;host;x-amz-date";
    let asked = format!(
        "POST\n{PATH}\n\ncontent-type:{JSON}\nhost:{host}\nx-amz-date:{date}\n\n{signed}\n{}",
        hex(&Sha256::digest(body))
    );
    let scope = format!("{day}/{}/ses/aws4_request", ses.region);
    let to_sign = format!("AWS4-HMAC-SHA256\n{date}\n{scope}\n{}", hex(&Sha256::digest(asked)));
    let secret = zeroize::Zeroizing::new(format!("AWS4{}", ses.secret_access_key.as_str()));
    let key = [ses.region.as_str(), "ses", "aws4_request"]
        .iter()
        .fold(hmac_sha256(secret.as_bytes(), day.as_bytes()), |key, part| hmac_sha256(&key, part.as_bytes()));
    let signature = hex(&hmac_sha256(&key, to_sign.as_bytes()));
    let id = &ses.access_key_id;
    let authorization =
        format!("AWS4-HMAC-SHA256 Credential={id}/{scope}, SignedHeaders={signed}, Signature={signature}");
    (date, authorization)
}

/// `mail` as a whole mail (MIME) with another one, `raw`, attached byte for
/// byte, so that the signature in it can still be checked. It is a mail in
/// the mail where it may be one (`message/rfc822` is never encoded, RFC 2046
/// §5.2.1), else a file. SES adds the date and the mail's own id.
fn with_mail_attached(from: &str, mail: &Outgoing<'_>, raw: &[u8]) -> Vec<u8> {
    let boundary = format!("=_{}", hex(&Sha256::digest(raw)));
    let mut whole = format!(
        "From: {from}\r\nTo: {}\r\nSubject: {}\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n--{boundary}\r\n",
        mail.to, mail.subject
    )
    .into_bytes();
    let text = mail.text.replace('\n', "\r\n");
    part(&mut whole, ["text/plain; charset=utf-8"; 2], "inline", text.as_bytes());
    whole.extend(format!("\r\n--{boundary}\r\n").bytes());
    let file = "attachment; filename=\"confirmation.eml\"";
    part(&mut whole, ["message/rfc822", "application/octet-stream"], file, raw);
    whole.extend(format!("\r\n--{boundary}--\r\n").bytes());
    whole
}

/// One part of a mail: `content` as it is, of the first kind, when it may
/// stand in a mail so, else base64, of the second kind.
fn part(whole: &mut Vec<u8>, [as_it_is, encoded]: [&str; 2], place: &str, content: &[u8]) {
    let mut head = |kind: &str, encoding: &str| {
        let head = format!(
            "Content-Type: {kind}\r\nContent-Disposition: {place}\r\nContent-Transfer-Encoding: {encoding}\r\n\r\n"
        );
        whole.extend(head.bytes());
    };
    if seven_bit(content) {
        head(as_it_is, "7bit");
        whole.extend(content);
    } else {
        head(encoded, "base64");
        for line in BASE64.encode(content).as_bytes().chunks(76) {
            whole.extend(line);
            whole.extend(b"\r\n");
        }
    }
}

/// Whether `content` may stand in a mail as it is (RFC 2045 §2.7): ASCII
/// without NUL, in lines of at most 998 characters, each ended by CR LF.
fn seven_bit(content: &[u8]) -> bool {
    let mut length = 0;
    let mut bytes = content.iter().peekable();
    while let Some(byte) = bytes.next() {
        match byte {
            b'\r' if bytes.next_if_eq(&&b'\n').is_some() => length = 0,
            0 | b'\r' | b'\n' | 128.. => return false,
            _ => length += 1,
        }
        if length > 998 {
            return false;
        }
    }
    true
}

/// Amazon's own address for tries: SES takes a mail to it as any other,
/// nobody gets it, and it counts for nothing.
const TRY_ADDRESS: &str = "success@simulator.amazonses.com";

/// `buwiz-cloud mail-try`: hands SES one mail of each kind for
/// [`TRY_ADDRESS`] with the server's own settings, and prints what became of
/// each. So the key, its right, the region and the way there are proven
/// before the server's own mails go through SES (docs/deploy.md).
pub async fn cli() -> ExitCode {
    let mailer = match Config::from_env() {
        Ok(Config { mail: mail @ MailConfig::Ses(_), account_origin, .. }) => Mailer::new(mail, &account_origin),
        Ok(_) => {
            eprintln!("With these settings no mail goes through Amazon SES: SES_REGION or its key is missing.");
            return ExitCode::FAILURE;
        }
        Err(error) => {
            eprintln!("{error:#}");
            return ExitCode::FAILURE;
        }
    };
    let mut all = ExitCode::SUCCESS;
    for (kind, result) in try_out(&mailer).await {
        match result {
            Ok(()) => println!("{kind}: taken"),
            Err(error) => {
                println!("{kind}: {error:#}");
                all = ExitCode::FAILURE;
            }
        }
    }
    all
}

/// One mail of each kind for [`TRY_ADDRESS`].
async fn try_out(mailer: &Mailer) -> [(&'static str, anyhow::Result<()>); 3] {
    let words = AppCodeWords { device: "Buwiz Forms on Mac", create: false, minutes: 5 };
    let made_up = b"From: try@buwiz.com\r\nSubject: A try\r\n\r\nThis mail is made up.\r\n";
    [
        ("a code", mailer.send_app_sign_in_code(TRY_ADDRESS, "000000", words).await),
        ("a notice", mailer.send_notice(TRY_ADDRESS, "A try", "This mail is a try.").await),
        (
            "a mail attached",
            mailer.send_confirmation_copy(TRY_ADDRESS, made_up, "mail-try").await.and_then(|sent| match sent {
                CopySent::Taken => Ok(()),
                CopySent::Unclear => Err(anyhow!("no clear answer from Amazon SES")),
            }),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    use super::super::mail::Attached;
    use super::*;

    const FROM: &str = "Buwiz <signin@buwiz.com>";

    fn made_up(endpoint: &str) -> SesConfig {
        SesConfig {
            region: "ap-southeast-1".into(),
            access_key_id: "AKIDEXAMPLEBUWIZ0001".into(),
            secret_access_key: "made-up/secret+for/the+test/of/our/signature".to_owned().into(),
            from: FROM.into(),
            endpoint: endpoint.into(),
        }
    }

    fn code_mail() -> Outgoing<'static> {
        Outgoing {
            to: "ana@example.test",
            subject: "042917 — your Buwiz code",
            text: "Your code is 042917.\n",
            html: None,
            attached: None,
            timeout: Duration::from_millis(300),
        }
    }

    /// The date, the body and the signature are of a request the AWS CLI
    /// (2.32.6) made with this key:
    /// `aws sesv2 send-email --endpoint-url http://127.0.0.1:64398 …`.
    #[test]
    fn a_request_is_signed_as_the_aws_cli_signs_it() {
        let body = r#"{"FromEmailAddress": "Buwiz <signin@buwiz.com>", "Destination": {"ToAddresses": ["ana@example.test"]}, "Content": {"Simple": {"Subject": {"Data": "042917 \u2014 your Buwiz code", "Charset": "UTF-8"}, "Body": {"Text": {"Data": "Your code is 042917.\n", "Charset": "UTF-8"}}}}}"#;
        let at = time::macros::datetime!(2026-12-24 08:50:34 +8);
        let (date, authorization) = sign(&made_up("http://127.0.0.1:64398"), body.as_bytes(), at);
        assert_eq!(date, "20261224T005034Z");
        assert_eq!(
            authorization,
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLEBUWIZ0001/20261224/ap-southeast-1/ses/aws4_request, \
             SignedHeaders=content-type;host;x-amz-date, \
             Signature=2ac7b7363c02d6321ed72d780dd3307deff1cb4321804c31d061de0ead406f72"
        );
        // And it asks for the same mail as the CLI did.
        assert_eq!(request(FROM, &code_mail()), serde_json::from_str::<Value>(body).unwrap());
    }

    #[test]
    fn a_mail_with_html_has_both_kinds_of_text() {
        let asked = request(FROM, &Outgoing { html: Some("<p>042917 — ñ</p>"), ..code_mail() });
        let body = &asked["Content"]["Simple"]["Body"];
        assert_eq!(body["Html"], json!({ "Data": "<p>042917 — ñ</p>", "Charset": "UTF-8" }));
        assert_eq!(body["Text"]["Data"], "Your code is 042917.\n");
    }

    /// The copy as a mail program reads it: its text, and the attached
    /// file's kind, name and bytes.
    fn copy_of(raw: &[u8]) -> (String, String, Vec<u8>) {
        let attached = Some(Attached { raw, idempotency_key: "id" });
        let subject = "A BIR confirmation for one of your TINs";
        let asked = request(FROM, &Outgoing { attached, subject, text: "One.\n\nTwo.", ..code_mail() });
        assert_eq!(asked["Destination"]["ToAddresses"], json!(["ana@example.test"]));
        let whole = BASE64.decode(asked["Content"]["Raw"]["Data"].as_str().unwrap()).unwrap();
        assert!(seven_bit(&whole), "the whole mail may be sent as it is");
        let mail = mail_parser::MessageParser::default().parse(&whole).unwrap();
        assert_eq!(mail.subject(), Some(subject));
        assert_eq!(mail.from().unwrap().first().unwrap().address(), Some("signin@buwiz.com"));
        assert_eq!(mail.to().unwrap().first().unwrap().address(), Some("ana@example.test"));
        assert_eq!((mail.text_body().len(), mail.attachments().len()), (1, 1));
        let file = mail.attachments().next().unwrap();
        assert_eq!(file.attachment_name(), Some("confirmation.eml"));
        let kind = file.content_type().unwrap();
        let kind = format!("{}/{}", kind.ctype(), kind.subtype().unwrap());
        (mail.body_text(0).unwrap().trim_end().into(), kind, file.decoded().into_owned())
    }

    #[test]
    fn the_copy_carries_the_birs_mail_byte_for_byte() {
        let plain = b"From: a@example.test\r\nSubject: One\r\n\r\nFile name: x.xml\r\n.\r\n  end ".to_vec();
        let (text, kind, bytes) = copy_of(&plain);
        assert_eq!(text, "One.\r\n\r\nTwo.");
        assert_eq!((kind.as_str(), &bytes), ("message/rfc822", &plain));

        // What may not stand in a mail as it is goes as a file.
        let long = [b"Subject: ".as_slice(), &[b'x'; 999], b"\r\n\r\nText\r\n"].concat();
        for raw in [&b"Subject: \xc3\xb1\r\n\r\nText\r\n"[..], b"Subject: One\n\nText\n", b"A\rB", b"A\0B", &long] {
            let (_, kind, bytes) = copy_of(raw);
            assert_eq!((kind.as_str(), bytes.as_slice()), ("application/octet-stream", raw));
        }
        assert!(seven_bit(&[&[b'x'; 998][..], b"\r\n", &[b'x'; 998]].concat()), "998 letters are a line");
    }

    /// Hands [`code_mail`] to a server that gives one of `answers` to each
    /// request (nothing: it hangs up; `None`: it never answers): the result,
    /// and how many requests came.
    async fn answered(answers: &[Option<&str>]) -> (Result<(), NotSent>, usize) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ses = made_up(&format!("http://{}", listener.local_addr().unwrap()));
        let (http, mail) = (reqwest::Client::new(), code_mail());
        let mut tries = 0;
        let server = async {
            for answer in answers {
                let (mut connection, _) = listener.accept().await.unwrap();
                let mut asked = Vec::new();
                while !asked.ends_with(b"}") {
                    assert!(connection.read_buf(&mut asked).await.unwrap() > 0);
                }
                tries += 1;
                match answer {
                    Some(answer) => connection.write_all(answer.as_bytes()).await.unwrap(),
                    None => std::future::pending().await,
                }
            }
            std::future::pending::<()>().await;
        };
        let result = tokio::select! {
            result = send(&http, &ses, &mail) => result,
            () = server => unreachable!("it waits for more"),
        };
        (result, tries)
    }

    #[tokio::test]
    async fn only_a_clear_no_lets_a_mail_be_tried_again() {
        let taken = Some("HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n");
        let slow_down = Some("HTTP/1.1 429 Too Many Requests\r\ncontent-length: 0\r\n\r\n");
        let failed = Some("HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\n\r\n");
        let later = Some("HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\n\r\n");
        let throttled = Some(
            "HTTP/1.1 400 Bad Request\r\nx-amzn-errortype: ThrottlingException:http://internal.example/\r\n\
             content-length: 0\r\n\r\n",
        );
        // SES took it, whatever becomes of its answer's words.
        let broken_off = Some("HTTP/1.1 200 OK\r\ncontent-length: 50\r\n\r\n{");
        for (answers, tries) in
            [(vec![taken], 1), (vec![broken_off], 1), (vec![later, taken], 2), (vec![throttled, taken], 2)]
        {
            let (result, tried) = answered(&answers).await;
            assert!(result.is_ok() && tried == tries, "{answers:?}: {tried}");
        }

        let paused = "HTTP/1.1 400 Bad Request\r\nx-amzn-errortype: SendingPausedException:http://internal.example/\r\n\
                      x-amzn-requestid: 0a1b-2c3d\r\ncontent-length: 34\r\n\r\n{\"message\":\"No: ana@example.test\"}";
        let refused = answered(&[Some(paused)]).await.0.unwrap_err();
        assert!(!refused.unclear);
        assert_eq!(
            format!("{:?}", refused.error).lines().next().unwrap(),
            "Amazon SES did not take the mail: 400 Bad Request, error `SendingPausedException`, request `0a1b-2c3d`"
        );
        let in_between = Some("HTTP/1.1 504 Gateway Timeout\r\ncontent-length: 0\r\n\r\n");
        for (answers, tries, unclear) in [
            (vec![slow_down, slow_down], 2, false),
            (vec![failed, failed], 2, false),
            (vec![later, later], 2, false),
            (vec![throttled, throttled], 2, false),
            (vec![Some("HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\n\r\n")], 1, false),
            (vec![in_between], 1, true),
            (vec![Some("")], 1, true),
            (vec![None], 1, true),
            (vec![later, None], 2, true),
        ] {
            let (result, tried) = answered(&answers).await;
            let failed = result.unwrap_err();
            assert_eq!((tried, failed.unclear), (tries, unclear), "{answers:?}: {:?}", failed.error);
            assert!(!format!("{:?}", failed.error).contains("ana@"), "{:?}", failed.error);
        }
        // Nobody listens there: the mail never left.
        let nobody = send(&reqwest::Client::new(), &made_up("http://127.0.0.1:9"), &code_mail()).await;
        assert!(!nobody.unwrap_err().unclear);
    }
}
