use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use p256::{EncodedPoint, ecdsa::SigningKey};
use rand::rngs::OsRng;

fn main() {
    let signing_key = SigningKey::random(&mut OsRng);
    let public_key = EncodedPoint::from(signing_key.verifying_key());

    println!(
        "VAPID_PUBLIC_KEY={}",
        URL_SAFE_NO_PAD.encode(public_key.as_bytes())
    );
    println!(
        "VAPID_PRIVATE_KEY={}",
        URL_SAFE_NO_PAD.encode(signing_key.to_bytes())
    );
}
