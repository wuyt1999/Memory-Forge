#![forbid(unsafe_code)]

#[cfg(any(test, target_os = "linux"))]
mod helper;
#[cfg(any(test, target_os = "linux"))]
mod server;
#[cfg(any(test, target_os = "linux"))]
mod storage;
#[cfg(test)]
mod tests;

fn main() -> std::process::ExitCode {
    #[cfg(target_os = "linux")]
    {
        let mut args = std::env::args_os().skip(1);
        if let (Some(mode), Some(root), None) = (args.next(), args.next(), args.next()) {
            if mode == "--stdio"
                && server::serve(root.into(), std::io::stdin(), std::io::stdout()).is_ok()
            {
                return std::process::ExitCode::SUCCESS;
            }
        }
    }
    std::process::ExitCode::FAILURE
}
