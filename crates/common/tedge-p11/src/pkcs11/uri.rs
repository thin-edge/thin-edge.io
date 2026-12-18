use anyhow::Context;
use std::borrow::Cow;
use std::collections::HashMap;

use crate::service::SecretString;

/// Attributes decoded from a PKCS #11 URL.
///
/// Attributes only relevant to us shall be put into fields and the rest is in `other` hashmap.
///
/// https://www.rfc-editor.org/rfc/rfc7512.html
#[derive(Debug, Default)]
pub struct Pkcs11Uri<'a> {
    pub token: Option<Cow<'a, str>>,
    pub serial: Option<Cow<'a, str>>,
    pub id: Option<Vec<u8>>,
    pub object: Option<Cow<'a, str>>,

    /// Slot the token is in.
    ///
    /// This addresses a slot directly, which is the only way to select between uninitialized
    /// tokens, as those have neither a label nor a serial. Note that slot ids are assigned by the
    /// module and may be reordered, so prefer the token/serial attributes to select an initialized
    /// token.
    pub slot_id: Option<u64>,
    pub other: HashMap<&'a str, Cow<'a, str>>,

    /// PIN to be used for the request.
    ///
    /// If not present, default PIN given by the server will be used.
    /// This is sensitive, so it shouldn't be printed.
    pub pin_value: Option<SecretString>,
}

impl<'a> Pkcs11Uri<'a> {
    pub fn parse(uri: &'a str) -> anyhow::Result<Self> {
        let uri = uri
            .strip_prefix("pkcs11:")
            .ok_or_else(|| anyhow::anyhow!("missing PKCS #11 URI scheme"))?;

        // separate path and query components, if there is no query separator, there's no query
        let (path, query) = match uri.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (uri, None),
        };

        // parse attributes, duplicate attributes are an error (RFC section 2.3)
        let pairs_iter = path.split(';').filter_map(|pair| pair.split_once('='));
        let mut pairs: HashMap<&str, &str> = HashMap::new();
        for (k, v) in pairs_iter {
            let prev_value = pairs.insert(k, v);
            if prev_value.is_some() {
                anyhow::bail!("PKCS#11 URI contains duplicate attribute ({k})");
            }
        }

        let token = pairs
            .remove("token")
            .map(|v| percent_encoding::percent_decode_str(v).decode_utf8_lossy());
        let serial = pairs
            .remove("serial")
            .map(|v| percent_encoding::percent_decode_str(v).decode_utf8_lossy());
        let object = pairs
            .remove("object")
            .map(|v| percent_encoding::percent_decode_str(v).decode_utf8_lossy());

        let id: Option<Vec<u8>> = pairs
            .remove("id")
            .map(|id| percent_encoding::percent_decode_str(id).collect());

        let slot_id = pairs
            .remove("slot-id")
            .map(|v| {
                v.parse::<u64>()
                    .with_context(|| format!("Invalid slot-id in PKCS #11 URI ({v})"))
            })
            .transpose()?;

        let other = pairs
            .into_iter()
            .map(|(k, v)| {
                (
                    k,
                    percent_encoding::percent_decode_str(v).decode_utf8_lossy(),
                )
            })
            .collect();

        // parse query attributes if present
        let mut qattr_pairs = HashMap::new();
        if let Some(query) = query {
            let qattr_pairs_iter = query.split('&').filter_map(|pair| pair.split_once('='));
            for (k, v) in qattr_pairs_iter {
                let prev_value = qattr_pairs.insert(k, v);
                if prev_value.is_some() {
                    anyhow::bail!("PKCS#11 URI contains duplicate attribute ({k})");
                }
            }
        }

        let pin_value = qattr_pairs
            .remove("pin-value")
            .map(|p| SecretString::new(p.to_string()));

        Ok(Self {
            token,
            serial,
            id,
            object,
            slot_id,
            other,
            pin_value,
        })
    }

    /// Add new attributes from `other` to `self`.
    ///
    /// If other contains new attributes not present in self, add them to self. If these
    /// attributes are already present in self, preserve value currently in self.
    pub fn append_attributes(&mut self, other: Self) {
        self.token = self.token.take().or(other.token);
        self.serial = self.serial.take().or(other.serial);
        self.id = self.id.take().or(other.id);
        self.object = self.object.take().or(other.object);
        self.slot_id = self.slot_id.or(other.slot_id);
        self.pin_value = self.pin_value.take().or(other.pin_value);

        for (attribute, value) in other.other {
            if !self.other.contains_key(attribute) {
                self.other.insert(attribute, value);
            }
        }
    }

    /// Whether `self` and `other` give different values for any attribute both of them have.
    ///
    /// Attributes present in only one of the URIs don't conflict. The PIN is not an attribute
    /// identifying a slot/token/key, so it is ignored.
    pub fn conflicts_with(&self, config: &Self) -> bool {
        fn differs<T: PartialEq>(a: &Option<T>, b: &Option<T>) -> bool {
            matches!((a, b), (Some(a), Some(b)) if a != b)
        }

        differs(&self.token, &config.token)
            || differs(&self.serial, &config.serial)
            || differs(&self.id, &config.id)
            || differs(&self.object, &config.object)
            || differs(&self.slot_id, &config.slot_id)
            || self
                .other
                .iter()
                .any(|(k, v)| config.other.get(k).is_some_and(|o| o != v))
    }

    /// Whether `config` selects a key by an attribute (`object` or `id`) that `self` doesn't have.
    ///
    /// Such a request selects another key or the whole token rather than the key of `config`,
    /// even if it doesn't [conflict](Self::conflicts_with) with any attribute of `config`.
    pub fn misses_key_attributes_of(&self, config: &Self) -> bool {
        (config.object.is_some() && self.object.is_none())
            || (config.id.is_some() && self.id.is_none())
    }

    /// Check if a PKCS11 URIs matches the other URI.
    ///
    /// A PKCS11 URI can identify slots, tokens and keys depending on which attributes are present.
    /// A URI can be used to query for these entities and valid responses are any slots/tokens/keys
    /// whose attributes are equal to query attributes, or have any value if the query doesn't
    /// specify the attribute.
    ///
    /// Attributes like pin-value that don't identify a slot/token/key don't count.
    ///
    /// The slot id is only compared when both URIs carry it, because URIs exported by
    /// tedge-p11-server identify tokens by label and serial and never include a slot id.
    pub fn matches(&self, other: &Self) -> bool {
        let matching_slot = match (self.slot_id, other.slot_id) {
            (Some(wanted), Some(actual)) => wanted == actual,
            _ => true,
        };
        let matching_token = (self.token.is_none() || self.token == other.token)
            && (self.serial.is_none() || self.serial == other.serial)
            && matching_slot;
        let matching_object = (self.object.is_none() || self.object == other.object)
            && (self.id.is_none() || self.id == other.id);

        matching_token && matching_object
    }
}

const PKCS11_ASCII_SET: &percent_encoding::AsciiSet =
    &percent_encoding::NON_ALPHANUMERIC.remove(b'-');

/// Percent-encode PKCS11 attribute values.
///
/// In contrast to more general URL percent-encoding, some characters like `-` don't need to be
/// percent-encoded in PKCS11 URIs[1], so we don't encode them. Note that if we did, encoding these
/// characters that don't have to be encoded is not a mistake, as any URI parser would eagerly
/// decode all percent-encode sequences, the difference is just better/worse readability for the
/// user.
///
/// [1]: https://www.rfc-editor.org/rfc/rfc7512.html#section-2.3
pub fn percent_encode(input: &str) -> String {
    percent_encoding::utf8_percent_encode(input, PKCS11_ASCII_SET).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_valid_pkcs11_uri() {
        // test input URIs taken from RFC examples section and combined with properties we actually use
        // https://www.rfc-editor.org/rfc/rfc7512.html#section-3
        let input = "pkcs11:token=The%20Software%20PKCS%2311%20Softtoken;\
            manufacturer=Snake%20Oil,%20Inc.;\
            model=1.0;\
            object=my-certificate;\
            type=cert;\
            id=%69%95%3E%5C%F4%BD%EC%91;\
            serial=\
            ?pin-source=file:/etc/token_pin";

        let attributes = Pkcs11Uri::parse(input).unwrap();

        assert_eq!(attributes.token.unwrap(), "The Software PKCS#11 Softtoken");
        assert_eq!(
            attributes.other.get("manufacturer").unwrap(),
            "Snake Oil, Inc."
        );
        assert_eq!(attributes.other.get("model").unwrap(), "1.0");
        assert_eq!(attributes.serial.unwrap(), "");
        assert_eq!(attributes.object.unwrap(), "my-certificate");
        assert_eq!(
            attributes.id,
            Some(vec![0x69, 0x95, 0x3e, 0x5c, 0xf4, 0xbd, 0xec, 0x91])
        );
    }

    #[test]
    fn decodes_slot_id() {
        let uri = Pkcs11Uri::parse("pkcs11:slot-id=3").unwrap();
        assert_eq!(uri.slot_id, Some(3));
    }

    #[test]
    fn fails_on_uris_with_an_invalid_slot_id() {
        let err = Pkcs11Uri::parse("pkcs11:slot-id=first").unwrap_err();
        assert!(err
            .to_string()
            .contains("Invalid slot-id in PKCS #11 URI (first)"));
    }

    #[test]
    fn fails_on_uris_with_duplicate_attributes() {
        let input = "pkcs11:token=my-token;token=my-token";
        let err = Pkcs11Uri::parse(input).unwrap_err();
        assert!(err
            .to_string()
            .contains("PKCS#11 URI contains duplicate attribute (token)"));
    }

    #[test]
    fn fails_on_uris_with_invalid_scheme() {
        let input = "not a pkcs#11 uri";
        let err = Pkcs11Uri::parse(input).unwrap_err();
        assert!(err.to_string().contains("missing PKCS #11 URI scheme"));
    }

    #[test]
    fn appends_attributes_correctly() {
        let mut uri1 = Pkcs11Uri::parse("pkcs11:token=token1").unwrap();
        let uri2 = Pkcs11Uri::parse(
            "pkcs11:token=token2;serial=serial2;id=%01%02;object=object2;key1=value1",
        )
        .unwrap();

        uri1.append_attributes(uri2);

        assert_eq!(uri1.token.unwrap(), "token1");
        assert_eq!(uri1.serial.unwrap(), "serial2");
        assert_eq!(uri1.id, Some(vec![0x01, 0x02]));
        assert_eq!(uri1.object.unwrap(), "object2");
        assert_eq!(uri1.other.get("key1").unwrap(), "value1");
    }

    #[test]
    fn appends_attributes_with_no_conflicts() {
        let mut uri1 = Pkcs11Uri::parse("pkcs11:").unwrap();
        let uri2 = Pkcs11Uri::parse(
            "pkcs11:token=token2;serial=serial2;id=%01%02;object=object2;key1=value1",
        )
        .unwrap();

        uri1.append_attributes(uri2);

        assert_eq!(uri1.token.unwrap(), "token2");
        assert_eq!(uri1.serial.unwrap(), "serial2");
        assert_eq!(uri1.id, Some(vec![0x01, 0x02]));
        assert_eq!(uri1.object.unwrap(), "object2");
        assert_eq!(uri1.other.get("key1").unwrap(), "value1");
    }

    #[test]
    fn does_not_override_existing_attributes() {
        let mut uri1 = Pkcs11Uri::parse(
            "pkcs11:token=token1;serial=serial1;id=%01;object=object1;key1=value1",
        )
        .unwrap();
        let uri2 = Pkcs11Uri::parse(
            "pkcs11:token=token2;serial=serial2;id=%02;object=object2;key2=value2",
        )
        .unwrap();

        uri1.append_attributes(uri2);

        assert_eq!(uri1.token.unwrap(), "token1");
        assert_eq!(uri1.serial.unwrap(), "serial1");
        assert_eq!(uri1.id, Some(vec![0x01]));
        assert_eq!(uri1.object.unwrap(), "object1");
        assert_eq!(uri1.other.get("key1").unwrap(), "value1");
        assert_eq!(uri1.other.get("key2").unwrap(), "value2");
    }

    #[test]
    fn detects_conflicting_attributes() {
        let parse = |s| Pkcs11Uri::parse(s).unwrap();

        assert!(parse("pkcs11:token=a").conflicts_with(&parse("pkcs11:token=b")));
        assert!(parse("pkcs11:slot-id=1").conflicts_with(&parse("pkcs11:slot-id=2")));
        assert!(parse("pkcs11:model=a").conflicts_with(&parse("pkcs11:model=b")));
        assert!(!parse("pkcs11:token=a").conflicts_with(&parse("pkcs11:token=a;serial=1")));
        assert!(!parse("pkcs11:token=a").conflicts_with(&parse("pkcs11:serial=1")));
        assert!(!parse("pkcs11:").conflicts_with(&parse("pkcs11:token=a")));
    }

    #[test]
    fn request_without_key_misses_key_attributes_of_config_naming_a_key() {
        let parse = |s| Pkcs11Uri::parse(s).unwrap();

        // `tedge cert create-csr` with `device.key_uri` unset sends no URI
        assert!(parse("pkcs11:").misses_key_attributes_of(&parse("pkcs11:object=k")));
        // `tedge hsm change-pin "pkcs11:token=token2"` sends a token URI
        assert!(parse("pkcs11:token=t").misses_key_attributes_of(&parse("pkcs11:token=t;id=%01")));
        assert!(
            !parse("pkcs11:token=t;object=k").misses_key_attributes_of(&parse("pkcs11:object=k"))
        );
        // a configured token URI doesn't restrict the keys of the token
        assert!(!parse("pkcs11:").misses_key_attributes_of(&parse("pkcs11:token=t")));
        assert!(!parse("pkcs11:token=t").misses_key_attributes_of(&parse("pkcs11:token=t")));
    }

    #[test]
    fn parses_pin_value() {
        let uri = Pkcs11Uri::parse(
            "pkcs11:token=Software%20PKCS%2311%20softtoken;
            manufacturer=Snake%20Oil,%20Inc.
            ?pin-value=the-pin",
        )
        .unwrap();
        assert_eq!(uri.pin_value.unwrap().expose(), "the-pin");
    }

    fn matches(filter: &str, uri: &str) -> bool {
        Pkcs11Uri::parse(filter)
            .unwrap()
            .matches(&Pkcs11Uri::parse(uri).unwrap())
    }

    #[test]
    fn empty_filter_matches_anything() {
        assert!(matches(
            "pkcs11:",
            "pkcs11:token=t1;serial=s1;object=k1;id=%01"
        ));
        assert!(matches("pkcs11:", "pkcs11:"));
    }

    #[test]
    fn matches_on_equal_identifying_attributes() {
        let key = "pkcs11:model=m;serial=s1;token=t1;id=%01;object=k1";
        assert!(matches("pkcs11:token=t1", key));
        assert!(matches("pkcs11:serial=s1", key));
        assert!(matches("pkcs11:token=t1;object=k1", key));
        assert!(matches("pkcs11:token=t1;id=%01", key));
        assert!(matches("pkcs11:token=t1;serial=s1;object=k1;id=%01", key));
    }

    #[test]
    fn does_not_match_on_different_identifying_attributes() {
        let key = "pkcs11:serial=s1;token=t1;id=%01;object=k1";
        assert!(!matches("pkcs11:token=t2", key));
        assert!(!matches("pkcs11:serial=s2", key));
        assert!(!matches("pkcs11:token=t1;object=k2", key));
        assert!(!matches("pkcs11:token=t1;id=%02", key));
    }

    #[test]
    fn attribute_missing_from_matched_uri_does_not_match() {
        assert!(!matches("pkcs11:token=t1;object=k1", "pkcs11:token=t1"));
    }

    #[test]
    fn non_identifying_attributes_are_ignored() {
        assert!(matches(
            "pkcs11:token=t1;model=other?pin-value=1234",
            "pkcs11:model=m;token=t1"
        ));
    }

    #[test]
    fn slot_id_is_only_compared_when_both_uris_have_it() {
        assert!(matches("pkcs11:slot-id=1", "pkcs11:token=t1"));
        assert!(matches("pkcs11:token=t1", "pkcs11:slot-id=1;token=t1"));
        assert!(matches("pkcs11:slot-id=1", "pkcs11:slot-id=1;token=t1"));
        assert!(!matches("pkcs11:slot-id=1", "pkcs11:slot-id=2;token=t1"));
    }
}
