//! The cookies of a session. They are stored with it: without them, every start would be a new sign-in, about which Apple
//! sends an email.

use jiff::{SignedDuration, Timestamp};
use reqwest::header::{HeaderMap, SET_COOKIE};
use serde::{Deserialize, Serialize};
use url::{Host, Url};

use crate::transport::http_date;

/// A hundred years.
const MAX_AGE: i64 = 3_155_760_000;

/// The field names are part of the format of stored sessions.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Cookie {
    name: String,
    value: String,
    domain: String,
    /// Only for this host, not its subdomains.
    #[serde(rename = "alone")]
    host_only: bool,
    path: String,
    #[serde(rename = "until")]
    expires: Option<Timestamp>,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct CookieJar(Vec<Cookie>);

impl CookieJar {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Stores the cookies of an answer from this URL.
    pub(crate) fn store(&mut self, from: &Url, headers: &HeaderMap, now: Timestamp) {
        for header in headers.get_all(SET_COOKIE).iter().filter_map(|value| value.to_str().ok()) {
            let Some(cookie) = Cookie::parse(from, header, now) else { continue };
            // A new value replaces the old one in place, so that an unchanged session compares equal.
            match self.0.iter().position(|c| c.is_replaced_by(&cookie)) {
                Some(index) if cookie.has_expired(now) => drop(self.0.remove(index)),
                Some(index) => self.0[index] = cookie,
                None if cookie.has_expired(now) => {}
                None => self.0.push(cookie),
            }
        }
    }

    /// Returns the `Cookie` header for a request to this URL.
    pub(crate) fn header(&self, to: &Url, now: Timestamp) -> Option<String> {
        let fitting = self.0.iter().filter(|c| c.belongs_to(to) && !c.has_expired(now));
        let pairs: Vec<_> = fitting.map(|c| format!("{}={}", c.name, c.value)).collect();
        (!pairs.is_empty()).then(|| pairs.join("; "))
    }
}

impl Cookie {
    fn parse(from: &Url, header: &str, now: Timestamp) -> Option<Self> {
        let host = from.host_str()?;
        let is_name = matches!(from.host(), Some(Host::Domain(_)));
        let mut parts = header.split(';');
        let (name, value) = parts.next()?.split_once('=')?;
        let mut cookie = Self {
            name: name.trim().into(),
            value: value.trim().into(),
            domain: host.into(),
            host_only: true,
            path: "/".into(),
            expires: None,
        };
        let mut max_age = None;
        for part in parts {
            let (key, value) = part.split_once('=').unwrap_or((part, ""));
            let value = value.trim();
            match key.trim().to_ascii_lowercase().as_str() {
                "domain" if !value.is_empty() => {
                    let domain = value.trim_start_matches('.').to_ascii_lowercase();
                    // A host cannot set cookies for another host or a top-level domain.
                    if host != domain && !(is_name && domain.contains('.') && is_below(host, &domain)) {
                        return None;
                    }
                    (cookie.domain, cookie.host_only) = (domain, false);
                }
                "path" if value.starts_with('/') => cookie.path = value.into(),
                "max-age" => max_age = value.parse::<i64>().ok(),
                "expires" => cookie.expires = http_date(value),
                _ => {}
            }
        }
        // Max-Age takes precedence over Expires.
        if let Some(seconds) = max_age {
            let age = SignedDuration::from_secs(seconds.clamp(-1, MAX_AGE));
            cookie.expires = now.checked_add(age).ok();
        }
        (!cookie.name.is_empty()).then_some(cookie)
    }

    fn is_replaced_by(&self, new: &Self) -> bool {
        self.name == new.name && self.domain == new.domain && self.path == new.path
    }

    fn has_expired(&self, now: Timestamp) -> bool {
        self.expires.is_some_and(|time| time <= now)
    }

    fn belongs_to(&self, url: &Url) -> bool {
        let Some(host) = url.host_str() else { return false };
        let same_host = host == self.domain || (!self.host_only && is_below(host, &self.domain));
        let below_path = url
            .path()
            .strip_prefix(&self.path)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/') || self.path.ends_with('/'));
        same_host && below_path
    }
}

/// Whether a host is a subdomain of a domain.
pub(crate) fn is_below(host: &str, domain: &str) -> bool {
    host.strip_suffix(domain).is_some_and(|rest| rest.ends_with('.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jar(from: &str, cookies: &[&str]) -> CookieJar {
        let mut headers = HeaderMap::new();
        for cookie in cookies {
            headers.append(SET_COOKIE, cookie.parse().unwrap());
        }
        let mut jar = CookieJar::default();
        jar.store(&from.parse().unwrap(), &headers, Timestamp::now());
        jar
    }

    fn sent(jar: &CookieJar, to: &str) -> String {
        jar.header(&to.parse().unwrap(), Timestamp::now()).unwrap_or_default()
    }

    #[test]
    fn cookies_go_where_they_belong() {
        let jar = jar(
            "https://setup.icloud.com/setup/ws/1/accountLogin",
            &[
                "WIDE=\"v=1:t=a==\"; Domain=.icloud.com; Path=/; Secure; HttpOnly",
                "HERE=2; Path=/setup; Secure",
                "FOREIGN=3; Domain=example.com",
                "ALL=4; Domain=com",
                "GONE=5; Expires=Thu, 01-Jan-1970 00:00:00 GMT",
                "LATER=6; Domain=icloud.com; Expires=Wed, 21 Oct 2099 07:28:00 GMT",
            ],
        );
        assert_eq!(sent(&jar, "https://setup.icloud.com/setup/ws/1/validate"), "WIDE=\"v=1:t=a==\"; HERE=2; LATER=6");
        assert_eq!(sent(&jar, "https://p1-photosupload.icloud.com/x"), "WIDE=\"v=1:t=a==\"; LATER=6");
        assert_eq!(sent(&jar, "https://setup.icloud.com/setups"), "WIDE=\"v=1:t=a==\"; LATER=6");
        assert_eq!(sent(&jar, "https://noticloud.com/"), "");
        // Without a domain, a cookie is only sent to the host that set it.
        assert_eq!(sent(&jar, "https://p1.setup.icloud.com/setup"), "WIDE=\"v=1:t=a==\"; LATER=6");
        assert_eq!(sent(&self::jar("http://127.0.0.1/", &["A=1; Domain=0.1", "B=2"]), "http://127.0.0.1/"), "B=2");
    }

    #[test]
    fn the_newest_counts_until_it_expires() {
        let from = "https://setup.icloud.com/";
        assert_eq!(sent(&jar(from, &["A=1", "A=2"]), from), "A=2");
        assert_eq!(sent(&jar(from, &["A=1", "A=x; Max-Age=0"]), from), "");
        assert_eq!(sent(&jar(from, &["A=1; Max-Age=9; Expires=Thu, 01-Jan-1970 00:00:00 GMT"]), from), "A=1");
        assert!(jar(from, &["A=1", "B=2", "A=1"]) == jar(from, &["A=1", "B=2"]), "unchanged");
        let kept = jar(from, &["A=1; Max-Age=9"]);
        assert_eq!(kept.header(&from.parse().unwrap(), Timestamp::now() + SignedDuration::from_secs(10)), None);
        let again: CookieJar = serde_json::from_str(&serde_json::to_string(&kept).unwrap()).unwrap();
        assert!(again == kept);
    }

    /// A two-digit year must not be read as the first century, or the cookie would be dropped.
    #[test]
    fn years_of_two_digits() {
        let from = "https://setup.icloud.com/";
        assert_eq!(sent(&jar(from, &["A=1; Expires=Wed, 21-Oct-65 07:28:00 GMT"]), from), "A=1");
        assert_eq!(sent(&jar(from, &["A=1; Expires=Thu, 01-Jan-70 00:00:00 GMT"]), from), "");
    }
}
