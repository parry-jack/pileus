//! Signs in with a password and a code, and stores the session for the other examples.
//!
//! ```text
//! cargo run --example sign_in [SESSION.json]
//! ```
//!
//! Security keys are not supported here, see `SecurityKeyChallenge`.

mod support;

use std::error::Error;
use std::io::Write;

use pileus::{CodeChallenge, CodeDelivery, ErrorKind, ICloud, SignIn, WebAccess};

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let path = support::session_path(1);
    let account = ask("Apple Account: ")?;
    let password = rpassword::prompt_password("Password: ")?;

    let icloud = match ICloud::sign_in(&account, &password).await? {
        SignIn::Complete(icloud) => icloud,
        SignIn::CodeRequired(challenge) => with_code(&challenge).await?,
        _ => return Err("this account does not use codes: it may have a security key".into()),
    };
    support::store(&path, &icloud.session())?;
    println!("Signed in. Keep {} private: anyone who has it is signed in too.", path.display());

    match icloud.web_access().await? {
        WebAccess::Allowed => {}
        WebAccess::Disabled => println!("Turn on \"Access iCloud Data on the Web\" in the settings of your iPhone."),
        _ => println!("Advanced Data Protection is on. Approve access on one of your devices first."),
    }
    Ok(())
}

async fn with_code(challenge: &CodeChallenge) -> Result<ICloud, Box<dyn Error>> {
    match challenge.request_code().await? {
        CodeDelivery::Sent => println!("Your devices show a code."),
        _ => println!("If your devices show no code, get one on an iPhone in Settings > [name] > Sign-In & Security."),
    }
    for (n, phone) in challenge.phone_numbers().iter().enumerate() {
        println!("Type sms{n} to get one as a text message to {}.", phone.masked());
    }
    let mut texted = None;
    loop {
        let answer = ask("Code: ")?;
        if let Some(n) = answer.strip_prefix("sms") {
            texted = n.parse().ok().and_then(|n: usize| challenge.phone_numbers().get(n));
            match texted {
                Some(phone) => challenge.request_sms(phone).await?,
                None => println!("Unknown phone number."),
            }
            continue;
        }
        let result = match texted {
            Some(phone) => challenge.submit_sms_code(phone, &answer).await,
            None => challenge.submit_code(&answer).await,
        };
        match result {
            Err(error) if error.kind() == ErrorKind::WrongCode => println!("Wrong code."),
            result => return Ok(result?),
        }
    }
}

fn ask(question: &str) -> Result<String, Box<dyn Error>> {
    print!("{question}");
    std::io::stdout().flush()?;
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line)? == 0 {
        return Err("nothing was typed".into());
    }
    Ok(line.trim().to_owned())
}
