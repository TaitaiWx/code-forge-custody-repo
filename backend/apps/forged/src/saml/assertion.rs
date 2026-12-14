use std::time::SystemTime;

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use forged_store::SamlAssertionClaim;
use jiff::{SignedDuration, Timestamp};
use saml_rs::{
    AuthnRequest, BrowserInput, ClockSkew, FormField, NameIdFormat, PendingAuthnRequest,
    PendingSnapshot, RelayStateParam, ReplayCache, ReplayKey, ReplayPolicy, SamlError,
    SamlValidationContext, SsoResponse, SsoSession, xml::dom,
};

use super::Provider;

const ASSERTION_NS: &str = "urn:oasis:names:tc:SAML:2.0:assertion";

pub(crate) struct VerifiedAssertion {
    pub request_id: Option<String>,
    pub assertions: Vec<SamlAssertionClaim>,
    pub subject: String,
    pub email: String,
    pub username: String,
}

#[derive(Default)]
struct AssertionClaims(Vec<SamlAssertionClaim>);

// Collect only successfully verified IDs. The caller commits their replay
// check and matching request together on the shared account database.
impl ReplayCache for AssertionClaims {
    fn check_and_store(&mut self, key: ReplayKey, expires_at: SystemTime) -> Result<(), SamlError> {
        if let ReplayKey::AssertionId(id) = key {
            self.0.push(SamlAssertionClaim {
                id: id.as_str().to_owned(),
                expires: expires_at
                    .try_into()
                    .map_err(|_| SamlError::TimeWindowInvalid {
                        field: saml_rs::error::TimeWindowField::ReplayExpiration,
                    })?,
            });
        }
        Ok(())
    }
}

impl Provider {
    pub(crate) fn verify(&self, response: &str, relay: Option<&str>) -> Result<VerifiedAssertion> {
        let xml = STANDARD.decode(response).context("decode SAML response")?;
        let document = dom::parse(std::str::from_utf8(&xml)?)?;
        ensure!(
            document.root.local_name == "Response",
            "invalid SAML response root"
        );
        // Use the request ID only to choose the validation mode. Both the
        // signed bearer correlation and the persisted request are checked later.
        let request_id = document.root.attr("InResponseTo");
        let mut fields = vec![FormField::new("SAMLResponse", response)];
        if let Some(value) = relay {
            fields.push(FormField::new("RelayState", value));
        }
        let input = BrowserInput::<SsoResponse>::post(fields);
        let mut claims = AssertionClaims::default();
        let now = SystemTime::now();
        let validation = SamlValidationContext::new(now, ReplayPolicy::RequireCache(&mut claims))
            .with_clock_skew(ClockSkew::from_millis(-180_000, 180_000));
        let session = if let Some(id) = request_id {
            let pending = PendingAuthnRequest::from_snapshot(
                PendingSnapshot::<AuthnRequest>::authn_request(
                    id,
                    RelayStateParam::absent(),
                    self.issuer(),
                    "post",
                    self.acs.as_str(),
                    "post",
                ),
            )?;
            self.sp.finish_sso(&self.idp, &pending, input, validation)?
        } else {
            self.sp
                .accept_unsolicited_sso(&self.idp, input, validation)?
        };
        ensure!(
            session.in_response_to().map(|id| id.as_str()) == request_id,
            "SAML response request ID mismatch"
        );
        let now = Timestamp::try_from(now)?;
        for instant in [
            session.response_issue_instant(),
            session.assertion_issue_instant(),
        ] {
            let issued = instant.as_str().parse::<Timestamp>()?;
            ensure!(
                (now - SignedDuration::from_secs(90)..=now + SignedDuration::from_mins(3))
                    .contains(&issued),
                "SAML response is outside the issue time window"
            );
        }
        ensure!(
            session.name_id().format() != Some(&NameIdFormat::Transient),
            "SAML needs a stable NameID"
        );
        let subject = session.name_id().value().trim().to_owned();
        ensure!(
            !subject.is_empty() && subject.len() <= 1024 && !subject.chars().any(char::is_control),
            "invalid SAML NameID"
        );

        let (email, username) = identity_attributes(&session, &subject)?;
        Ok(VerifiedAssertion {
            request_id: request_id.map(str::to_owned),
            assertions: claims.0,
            subject,
            email,
            username,
        })
    }
}

fn identity_attributes(session: &SsoSession, subject: &str) -> Result<(String, String)> {
    // Match FriendlyName as well as Name on the assertion selected by the
    // validator. Only authenticated XML is used here.
    let document = uppsala::parse(&session.raw_flow().saml_content)
        .map_err(|_| anyhow::anyhow!("invalid authenticated SAML XML"))?;
    let root = document
        .document_element()
        .context("missing SAML response root")?;
    let is_tag = |id, name| {
        document
            .element(id)
            .is_some_and(|element| element.matches_name_ns(ASSERTION_NS, name))
    };
    let assertion = std::iter::once(root)
        .chain(document.children_iter(root))
        .find(|&id| {
            is_tag(id, "Assertion")
                && document
                    .element(id)
                    .and_then(|element| attribute(element, "ID"))
                    == Some(session.assertion_id().as_str())
        })
        .context("missing validated SAML assertion")?;
    let mut email = "";
    let mut username = "";
    let mut uid = "";
    for id in document
        .children_iter(assertion)
        .filter(|&id| is_tag(id, "AttributeStatement"))
        .flat_map(|id| document.children_iter(id))
        .filter(|&id| is_tag(id, "Attribute"))
    {
        let Some(element) = document.element(id) else {
            continue;
        };
        let Some(value) = document
            .children_iter(id)
            .find(|&id| is_tag(id, "AttributeValue"))
            .and_then(|id| {
                document
                    .children_iter(id)
                    .find_map(|text| document.text_content(text))
            })
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            continue;
        };
        for field in [
            attribute(element, "Name"),
            attribute(element, "FriendlyName"),
        ]
        .into_iter()
        .flatten()
        {
            let lower = field.trim().to_ascii_lowercase();
            match lower.as_str() {
                "preferred_username" => username = value,
                "uid" => uid = value,
                "email" | "mail" | "emailaddress" | "urn:oid:0.9.2342.19200300.100.1.3" => {
                    email = value
                }
                name if name.ends_with("/emailaddress") => email = value,
                _ => (),
            }
        }
    }
    if email.is_empty() && subject.contains('@') {
        email = subject;
    }
    let username = [
        username,
        uid,
        local_part(email),
        local_part(subject),
        subject,
    ]
    .into_iter()
    .find(|name| !name.is_empty())
    .unwrap_or(subject);
    Ok((email.to_owned(), username.to_owned()))
}

fn attribute<'a>(node: &'a uppsala::Element<'_>, name: &str) -> Option<&'a str> {
    node.attributes
        .iter()
        .find(|attr| attr.name.matches(None, name))
        .map(|attr| attr.value.as_ref())
}

fn local_part(value: &str) -> &str {
    value.split_once('@').map_or("", |(local, _)| local)
}
