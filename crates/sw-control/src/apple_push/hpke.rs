//! Sealing to a registered device with RFC 9180 authenticated HPKE.

use super::*;
use ::hpke::{
    Deserializable, Kem as _, OpModeS, Serializable, aead::ChaCha20Poly1305, kdf::HkdfSha256,
    kem::X25519HkdfSha256 as Kem,
};

const INFO: &[u8] = b"spywake/apple-notification/v1";

pub(super) struct Key(<Kem as ::hpke::Kem>::PrivateKey);

impl Key {
    pub(super) fn new(private: &[u8; 32]) -> Result<Self> {
        Deserializable::from_bytes(private)
            .map(Self)
            .map_err(|_| Error::Unavailable)
    }

    pub(super) fn public(&self) -> [u8; 32] {
        Kem::sk_to_pk(&self.0).to_bytes().into()
    }

    pub(super) fn seal(
        &self,
        recipient: &[u8],
        mut header: Vec<u8>,
        plain: &[u8],
    ) -> Result<Vec<u8>> {
        let sender = OpModeS::Auth((self.0.clone(), Kem::sk_to_pk(&self.0)));
        let (enc, mut context) = Deserializable::from_bytes(recipient)
            .and_then(|recipient| {
                ::hpke::setup_sender::<ChaCha20Poly1305, HkdfSha256, Kem>(&sender, &recipient, INFO)
            })
            .map_err(|_| Error::Rule("invalid_value"))?;
        let cipher = context
            .seal(plain, &header)
            .map_err(|_| Error::Unavailable)?;
        header.extend(enc.to_bytes());
        header.extend(cipher);
        Ok(header)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in crate::apple_push) fn open(key: &Key, sender: &[u8], blob: &[u8]) -> Result<Vec<u8>> {
        let (header, rest) = blob.split_at(41);
        let (enc, cipher) = rest.split_at(32);
        let open = || {
            let sender = ::hpke::OpModeR::Auth(Deserializable::from_bytes(sender)?);
            let enc = Deserializable::from_bytes(enc)?;
            ::hpke::setup_receiver::<ChaCha20Poly1305, HkdfSha256, Kem>(
                &sender, &key.0, &enc, INFO,
            )?
            .open(cipher, header)
        };
        open().map_err(|_: ::hpke::HpkeError| Error::Unavailable)
    }

    #[test]
    fn fresh_authenticated_envelopes_bind_the_header_and_sender() {
        let sender = Key::new(&[11; 32]).unwrap();
        let receiver = Key::new(&[22; 32]).unwrap();
        let pubkey = receiver.public();
        let mut header = vec![1];
        header.extend(1_800_000_250_i64.to_be_bytes());
        header.extend([0x33; 16]);
        header.extend([0x44; 16]);
        let event = br#"{"camera_id":"camera","camera_name":"Front Door","class":"person","description":"Person at Front Door","incident_id":"incident","start_us":1800000000000000,"phase":"start"}"#;
        let first = sender.seal(&pubkey, header.clone(), event).unwrap();
        let mut second = sender.seal(&pubkey, header, event).unwrap();
        assert_ne!(first, second);
        assert_eq!(open(&receiver, &sender.public(), &first).unwrap(), event);
        assert!(open(&receiver, &pubkey, &first).is_err());
        second[25] ^= 1;
        assert!(open(&receiver, &sender.public(), &second).is_err());
        // A key that gives the same secret whoever seals, and one of the wrong length.
        for bad in [&[0; 32][..], &[22; 31]] {
            assert!(sender.seal(bad, vec![], &[]).is_err());
        }
    }
    #[test]
    fn rust_opens_the_rust_and_cryptokit_envelopes() {
        let vectors: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../shared-fixtures/ApplePushVectors.json"
        ))
        .unwrap();
        let decode = |key: &str| STANDARD.decode(vectors[key].as_str().unwrap()).unwrap();
        let sender = Key::new(&decode("sender_private").try_into().unwrap()).unwrap();
        let receiver = Key::new(&decode("receiver_private").try_into().unwrap()).unwrap();
        let public = sender.public();
        for implementation in ["rust", "swift"] {
            assert_eq!(
                open(&receiver, &public, &decode(implementation)).unwrap(),
                vectors["event"].as_str().unwrap().as_bytes(),
                "{implementation}"
            );
        }
    }
}
