fn main() -> std::process::ExitCode {
    smithplates_http_core::cli::run(smithplates_http_python::BACKEND, env!("CARGO_PKG_VERSION"))
}
