#[path = "../../build_res.rs"]
mod build_res;

fn main() {
    build_res::embed_app_icon();
}
