//! Only the embedded assets are addressable.
use super::{
    data::Problem,
    web::{self, Response},
};

const INDEX: &str = include_str!("../../webapp/page/index.html");

pub(super) fn serve(prefix: &str, path: &str) -> Result<Response, Problem> {
    let mut response = match path {
        "/app" => return Ok(Response::redirect(&format!("{prefix}/app/"))),
        "/app/app.js" => Response::asset(
            "text/javascript; charset=utf-8",
            include_bytes!("../../webapp/page/app.js"),
        ),
        "/app/app.css" => Response::asset(
            "text/css; charset=utf-8",
            include_bytes!("../../webapp/page/app.css"),
        ),
        "/app/app.woff2" => {
            Response::asset("font/woff2", include_bytes!("../../webapp/page/app.woff2"))
        }
        "/app/licenses.md" => Response::asset(
            "text/markdown; charset=utf-8",
            include_bytes!("../../webapp/page/licenses.md"),
        ),
        _ => {
            let name = path.strip_prefix("/app/").ok_or(Problem::NOT_FOUND)?;
            if name.contains(['/', '.']) {
                return Err(Problem::NOT_FOUND);
            }
            let nonce = web::secret().map_err(|_| Problem::UNAVAILABLE)?;
            let mut page = Response::html(INDEX.replace("__CSP_NONCE__", &nonce));
            page.policy = policy(&format!(" 'nonce-{nonce}'"));
            return Ok(page);
        }
    };
    response.policy = policy("");
    Ok(response)
}

fn policy(nonce: &str) -> String {
    format!(
        "default-src 'none'; script-src 'self'; style-src 'self'{nonce}; connect-src 'self'; font-src 'self'; img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    )
}
