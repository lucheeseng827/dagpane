//! What a request asks: an address, and for an API that is asked in a `POST` the JSON it is sent.

use serde_json::Value;

use crate::text::shown;

use super::pages::{param_of, with_param};

/// One request's address and body. With no body it is a `GET`.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Ask {
    pub(super) url: String,
    pub(super) body: Option<Value>,
}

impl Ask {
    /// This with `param` set to `value`: in the body where there is one, at the end of the names
    /// `param` gives with dots between, and in the query of the address otherwise.
    pub(super) fn with(&self, param: &str, value: &str, counted: bool) -> Result<Ask, String> {
        let Some(body) = &self.body else {
            return Ok(Ask {
                url: with_param(&self.url, param, value),
                body: None,
            });
        };
        let mut body = body.clone();
        // A count is a number in a body; a token is a string, whatever it is made of.
        let value = match value.parse::<u64>() {
            Ok(n) if counted => Value::from(n),
            _ => Value::from(value),
        };
        let mut at = &mut body;
        for name in param.split('.') {
            // A null is a field that is written out before it has a value.
            if at.is_null() {
                *at = Value::Object(serde_json::Map::new());
            }
            at = match at {
                Value::Object(fields) => fields.entry(name).or_insert(Value::Null),
                _ => {
                    return Err(format!(
                        "`{}` leads through something in `body` that is not an object",
                        shown(param)
                    ))
                }
            };
        }
        *at = value;
        Ok(Ask {
            url: self.url.clone(),
            body: Some(body),
        })
    }

    /// What this says for `param` already, where [`Ask::with`] would set it.
    pub(super) fn says(&self, param: &str) -> Option<String> {
        let Some(body) = &self.body else {
            return param_of(&self.url, param);
        };
        let mut at = body;
        for name in param.split('.') {
            at = at.get(name)?;
        }
        match at {
            Value::Null => None,
            Value::String(text) => Some(text.clone()),
            other => Some(other.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_parameter_of_a_body_is_set_where_its_name_leads() {
        let ask = |body| Ask {
            url: "http://a/x?after=1".into(),
            body: Some(body),
        };
        let with = |body, param, value, counted| ask(body).with(param, value, counted);
        assert_eq!(
            with(json!({"q": 1}), "after", "12", false),
            Ok(ask(json!({"q": 1, "after": "12"})))
        );
        assert_eq!(
            with(
                json!({"variables": {"n": 5, "after": null}}),
                "variables.after",
                "c",
                false
            ),
            Ok(ask(json!({"variables": {"n": 5, "after": "c"}})))
        );
        assert_eq!(
            with(json!({}), "page.from", "20", true),
            Ok(ask(json!({"page": {"from": 20}})))
        );
        assert!(with(json!({"page": 1}), "page.from", "20", true).is_err());
        assert!(with(json!([1]), "after", "c", false).is_err());
        assert_eq!(ask(json!({"from": 40})).says("from"), Some("40".into()));
        assert_eq!(ask(json!({"from": null})).says("from"), None);
        assert_eq!(ask(json!({})).says("after"), None, "never the address's");
    }
}
