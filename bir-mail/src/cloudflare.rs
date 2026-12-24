//! The program's surroundings on Cloudflare Workers: the two events, the
//! settings, the store, the clock and the web requests.

use std::collections::HashMap;
use std::time::Duration;

use worker::{
    Bucket, Context, Date, Delay, Env, Error, Fetch, ForwardableEmailMessage, Headers, Method, Object,
    Request as WebRequest, RequestInit, RequestRedirect, ScheduleContext, ScheduledEvent, console_error, console_log,
    event,
};

use crate::{Answer, Arrival, Fault, Outside, Request, Response, Settings, UNKNOWN_RECIPIENT};

/// The store of the letters that wait, as wrangler.toml names it.
const LETTERS: &str = "LETTERS";
/// A kept letter's own field for the address it came to.
const TO: &str = "to";

#[event(email)]
async fn email(message: ForwardableEmailMessage, env: Env, _: Context) -> worker::Result<()> {
    let settings = settings(&env);
    let outside = Cloudflare(env);
    let (to, from) = (message.to(), message.headers().get("from").ok().flatten().unwrap_or_default());
    // The platform's own number, which is never negative and never near a
    // number that a size cannot hold.
    let arrival = Arrival { to: &to, from: &from, size: message.raw_size() as usize };
    match crate::receive(&outside, &settings, arrival, async || message.raw_bytes().await).await {
        Answer::Taken => Ok(()),
        Answer::Refused => {
            message.set_reject(UNKNOWN_RECIPIENT);
            Ok(())
        }
        // Cloudflare answers an error from here with a temporary refusal, so
        // the sending server tries again later. README.md names the page that
        // says so, and how it is proved before any real letter comes.
        Answer::Later => Err(Error::RustError("this letter must come again later".to_owned())),
    }
}

#[event(scheduled)]
async fn scheduled(_: ScheduledEvent, env: Env, _: ScheduleContext) {
    let settings = settings(&env);
    let outside = Cloudflare(env);
    if let Err(fault) = crate::push_due(&outside, &settings).await {
        outside.complain(&format!("the scheduled run stopped: {fault}"));
    }
}

fn settings(env: &Env) -> Settings {
    let value = |name: &str| env.var(name).ok().map(|value| value.to_string());
    Settings::from_values(
        value("BIR_MAIL_DOMAIN").as_deref(),
        value("BIR_MAIL_PUSH_URL").as_deref(),
        value("TIN_PUSH_SECRET").as_deref(),
        value("TIN_TEST_SENDER").as_deref(),
    )
}

struct Cloudflare(Env);

impl Cloudflare {
    fn letters(&self) -> Result<Bucket, Fault> {
        Ok(self.0.bucket(LETTERS)?)
    }
}

impl From<Error> for Fault {
    fn from(error: Error) -> Self {
        Self(error.to_string())
    }
}

impl Outside for Cloudflare {
    fn now(&self) -> i64 {
        i64::try_from(Date::now().as_millis() / 1_000).unwrap_or(i64::MAX)
    }

    async fn sleep(&self, time: Duration) {
        Delay::from(time).await;
    }

    fn random(&self) -> Result<String, Fault> {
        let mut bytes = [0_u8; 16];
        getrandom::getrandom(&mut bytes).map_err(|error| Fault(error.to_string()))?;
        Ok(crate::hex(&bytes))
    }

    async fn send(&self, request: Request) -> Result<Response, Fault> {
        let headers = Headers::new();
        for (name, value) in &request.headers {
            headers.set(name, value)?;
        }
        let mut init = RequestInit::new();
        init.with_method(Method::from(request.method.to_owned()))
            .with_headers(headers)
            .with_redirect(RequestRedirect::Manual);
        if !request.body.is_empty() {
            init.with_body(Some(request.body.into()));
        }
        let mut response = Fetch::Request(WebRequest::new_with_init(&request.url, &init)?).send().await?;
        Ok(Response { status: response.status_code(), body: response.bytes().await? })
    }

    async fn put(&self, key: &str, to: &str, raw: &[u8]) -> Result<(), Fault> {
        let letters = self.letters()?;
        let mut entry = letters.put(key, raw.to_vec());
        if !to.is_empty() {
            entry = entry.custom_metadata(HashMap::from([(TO.to_owned(), to.to_owned())]));
        }
        let kept = entry.execute().await?;
        kept.map(drop).ok_or_else(|| Fault("the store did not keep it".to_owned()))
    }

    async fn get(&self, key: &str) -> Result<Option<(String, Vec<u8>)>, Fault> {
        let Some(letter) = self.letters()?.get(key).execute().await? else { return Ok(None) };
        let to = letter.custom_metadata()?.remove(TO).unwrap_or_default();
        let raw = letter.body().ok_or_else(|| Fault("it has no text".to_owned()))?.bytes().await?;
        Ok(Some((to, raw)))
    }

    async fn delete(&self, key: &str) -> Result<(), Fault> {
        Ok(self.letters()?.delete(key).await?)
    }

    async fn keys(&self, limit: u32) -> Result<Vec<String>, Fault> {
        let listed = self.letters()?.list().limit(limit).execute().await?;
        Ok(listed.objects().iter().map(Object::key).collect())
    }

    fn note(&self, line: &str) {
        console_log!("{line}");
    }

    fn complain(&self, line: &str) {
        console_error!("{line}");
    }
}
