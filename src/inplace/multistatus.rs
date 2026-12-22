//! Rewriting a streamed `207 Multi-Status` one `<d:response>` at a time.
//!
//! The Nextcloud surface streams its listings page by page. The layer's
//! decorations (share mounts, system tags) work on whole responses, so the
//! body is cut at response boundaries as it passes: memory stays at one
//! chunk plus one response, whatever the listing's size.

use std::future::Future;

use axum::body::{Body, Bytes};
use axum::http::{Response, header};
use futures::StreamExt;

/// A piece of a multistatus body: a whole response, or what lies between.
#[derive(Debug, PartialEq, Eq)]
pub enum Piece {
    Between(Vec<u8>),
    Response(Vec<u8>),
}

/// Apply `f` to each complete `<d:response>…</d:response>`; everything
/// between responses passes through unchanged.
pub fn map_responses(
    r: Response<Body>,
    f: impl Fn(Vec<u8>) -> Vec<u8> + Send + Sync + 'static,
) -> Response<Body> {
    let f = std::sync::Arc::new(f);
    map_response_batches(r, move |blocks| {
        let f = f.clone();
        async move { blocks.into_iter().map(|b| f(b)).collect() }
    })
}

/// Hand the complete responses of each chunk to `f` together, so one
/// query can serve a whole page. `f` returns them in the same order.
pub fn map_response_batches<F, Fut>(r: Response<Body>, mut f: F) -> Response<Body>
where
    F: FnMut(Vec<Vec<u8>>) -> Fut + Send + 'static,
    Fut: Future<Output = Vec<Vec<u8>>> + Send,
{
    let (mut parts, body) = r.into_parts();
    parts.headers.remove(header::CONTENT_LENGTH);
    let mut stream = body.into_data_stream();
    let out = async_stream::stream! {
        let mut buf: Vec<u8> = Vec::new();
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(c) => {
                    buf.extend_from_slice(&c);
                    let pieces = drain(&mut buf);
                    let out = apply(pieces, &mut f).await;
                    if !out.is_empty() {
                        yield Ok::<Bytes, axum::Error>(Bytes::from(out));
                    }
                }
                Err(e) => {
                    yield Err(e);
                    return;
                }
            }
        }
        if !buf.is_empty() {
            yield Ok(Bytes::from(buf));
        }
    };
    Response::from_parts(parts, Body::from_stream(out))
}

async fn apply<F, Fut>(pieces: Vec<Piece>, f: &mut F) -> Vec<u8>
where
    F: FnMut(Vec<Vec<u8>>) -> Fut,
    Fut: Future<Output = Vec<Vec<u8>>>,
{
    let mut blocks = Vec::new();
    for p in &pieces {
        if let Piece::Response(b) = p {
            blocks.push(b.clone());
        }
    }
    let mut mapped = if blocks.is_empty() {
        Vec::new()
    } else {
        f(blocks).await
    }
    .into_iter();
    let mut out = Vec::new();
    for p in pieces {
        match p {
            Piece::Between(b) => out.extend_from_slice(&b),
            Piece::Response(b) => out.extend_from_slice(&mapped.next().unwrap_or(b)),
        }
    }
    out
}

/// Take everything in `buf` up to the end of its last complete response,
/// cut into pieces; keep the rest for the next chunk.
pub fn drain(buf: &mut Vec<u8>) -> Vec<Piece> {
    const OPEN: &[u8] = b"<d:response>";
    const CLOSE: &[u8] = b"</d:response>";
    let mut out = Vec::new();
    let mut i = 0;
    let between = |out: &mut Vec<Piece>, b: &[u8]| {
        if !b.is_empty() {
            out.push(Piece::Between(b.to_vec()));
        }
    };
    loop {
        let Some(start) = find_bytes(&buf[i..], OPEN).map(|s| s + i) else {
            // No response starts here; keep a tail that could begin one.
            let keep = buf.len().saturating_sub(OPEN.len() - 1).max(i);
            between(&mut out, &buf[i..keep]);
            i = keep;
            break;
        };
        let Some(end) = find_bytes(&buf[start..], CLOSE).map(|e| e + start + CLOSE.len()) else {
            between(&mut out, &buf[i..start]);
            i = start;
            break;
        };
        between(&mut out, &buf[i..start]);
        out.push(Piece::Response(buf[start..end].to_vec()));
        i = end;
    }
    buf.drain(..i);
    out
}

pub fn find_bytes(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responses_are_found_across_chunks() {
        let mut buf = Vec::new();
        let mut out = Vec::new();
        for chunk in [
            "<ms><d:resp",
            "onse>a</d:res",
            "ponse><d:response>b</d:response></ms>",
        ] {
            buf.extend_from_slice(chunk.as_bytes());
            for p in drain(&mut buf) {
                match p {
                    Piece::Between(b) => out.extend(b),
                    Piece::Response(b) => out.extend(b.to_ascii_uppercase()),
                }
            }
        }
        out.extend(buf);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "<ms><D:RESPONSE>A</D:RESPONSE><D:RESPONSE>B</D:RESPONSE></ms>"
        );
    }
}
