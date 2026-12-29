//! Shared helpers.

use std::time::Duration;

use fake_icloud::{APPLE_ACCOUNT, CODE, FakeICloud, PASSWORD};
use pileus::photos::{Library, PhotoId};
use pileus::{CodeChallenge, Endpoints, ErrorKind, ICloud, ICloudBuilder, Result, RetryPolicy, SignIn};

/// Three attempts with a short delay.
pub(crate) const QUICK: RetryPolicy =
    RetryPolicy::none().max_attempts(3).initial_delay(Duration::from_millis(1)).max_delay(Duration::from_millis(4));

pub(crate) fn builder(fake: &FakeICloud) -> ICloudBuilder {
    let endpoints = Endpoints::default().with_auth(fake.auth_url()).unwrap().with_setup(fake.setup_url()).unwrap();
    let endpoints = endpoints.with_home(fake.home_url()).unwrap();
    ICloud::builder().endpoints(endpoints).retry_policy(QUICK).timeout(Duration::from_secs(5))
}

pub(crate) async fn code_challenge(builder: ICloudBuilder) -> CodeChallenge {
    match builder.sign_in(APPLE_ACCOUNT, PASSWORD).await.unwrap() {
        SignIn::CodeRequired(challenge) => challenge,
        other => panic!("no code is wanted: {other:?}"),
    }
}

pub(crate) async fn sign_in_with(builder: ICloudBuilder) -> ICloud {
    code_challenge(builder).await.submit_code(CODE).await.unwrap()
}

/// A simulated iCloud and a signed-in client.
pub(crate) async fn start() -> (FakeICloud, ICloud) {
    let fake = FakeICloud::start().await;
    let icloud = sign_in_with(builder(&fake)).await;
    (fake, icloud)
}

/// The personal library and the Shared Library.
pub(crate) async fn libraries(icloud: &ICloud) -> (Library, Library) {
    let libraries = icloud.photos().libraries().await.unwrap();
    <[Library; 2]>::try_from(libraries).unwrap().into()
}

/// The id of a photo that was added with this name.
pub(crate) fn id(name: &str) -> PhotoId {
    PhotoId::new(name, format!("m-{name}"))
}

pub(crate) fn kind<T>(result: Result<T>) -> Option<ErrorKind> {
    result.err().map(|error| error.kind())
}
