//! An example test for a program that uses Pileus.

use fake_icloud::{APPLE_ACCOUNT, CODE, FakeICloud, PASSWORD, PERSONAL};
use pileus::{Endpoints, ICloud, SignIn};

/// Starts a simulated iCloud and signs in.
async fn start() -> (FakeICloud, ICloud) {
    let fake = FakeICloud::start().await;
    let endpoints = Endpoints::default().with_auth(fake.auth_url()).unwrap().with_setup(fake.setup_url()).unwrap();
    let endpoints = endpoints.with_home(fake.home_url()).unwrap();
    let signed_in = ICloud::builder().endpoints(endpoints).sign_in(APPLE_ACCOUNT, PASSWORD).await.unwrap();
    let SignIn::CodeRequired(challenge) = signed_in else { panic!("expected a code challenge") };
    (fake, challenge.submit_code(CODE).await.unwrap())
}

#[tokio::test]
async fn a_photo_has_two_records() {
    let (fake, icloud) = start().await;
    fake.put_photo(PERSONAL, "IMG_0001.HEIC", b"a photo");

    let personal = icloud.photos().personal_library().await.unwrap();
    assert_eq!(personal.changes(None).await.unwrap().changes.len(), 2);

    fake.assert_no_complaints();
}
