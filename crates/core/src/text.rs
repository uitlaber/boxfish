//! Texts for errors that come from the system and from libraries.

use crate::seal::NoKey;
use std::io::{Error, ErrorKind};

/// Says what went wrong with a file or the network. The system's own words
/// depend on its language; its error code is kept for a search.
pub fn io_text(error: &Error) -> String {
    use ErrorKind::*;
    // Windows: the file is open in another program, or a part of it is locked.
    let busy = cfg!(windows) && matches!(error.raw_os_error(), Some(32 | 33));
    let text = match error.kind() {
        _ if busy => t!("файл занят другой программой"),
        NotFound => t!("файл или папка не найдены"),
        PermissionDenied => t!("нет доступа"),
        AlreadyExists => t!("такой файл или папка уже есть"),
        IsADirectory => t!("это папка, а не файл"),
        NotADirectory => t!("это файл, а не папка"),
        DirectoryNotEmpty => t!("папка не пуста"),
        ReadOnlyFilesystem => t!("диск доступен только для чтения"),
        StorageFull | QuotaExceeded => t!("на диске нет места"),
        FileTooLarge => t!("файл слишком большой"),
        InvalidFilename => t!("недопустимое имя файла"),
        ResourceBusy | ExecutableFileBusy => t!("файл занят другой программой"),
        InvalidData => t!("данные повреждены или в неизвестном формате"),
        UnexpectedEof => t!("данные оборвались"),
        ConnectionRefused => t!("соединение отклонено"),
        ConnectionReset | ConnectionAborted | BrokenPipe | NotConnected => {
            t!("соединение оборвано")
        }
        NetworkUnreachable | NetworkDown => t!("сеть недоступна"),
        HostUnreachable => t!("до сервера нет маршрута"),
        AddrInUse => t!("порт уже занят"),
        AddrNotAvailable => t!("такой адрес недоступен на этом компьютере"),
        TimedOut => t!("время ожидания вышло"),
        OutOfMemory => t!("не хватает памяти"),
        Unsupported => t!("система этого не поддерживает"),
        _ => t!("системная ошибка"),
    };
    if let Some(no_key) = error.get_ref().and_then(|e| e.downcast_ref::<NoKey>()) {
        return no_key.to_string();
    }
    match error.raw_os_error() {
        Some(code) => t!("{text} (код {code})", text = text, code = code),
        None => text.into(),
    }
}

/// The chain of an error without the words of libraries: our own texts, plus
/// what the system said, translated. Never empty.
pub fn error_text(error: &anyhow::Error) -> String {
    let mut parts: Vec<String> = Vec::new();
    for cause in error.chain() {
        if let Some(io) = cause.downcast_ref::<Error>() {
            parts.push(io_text(io));
            // Whatever an I/O error wraps is the same thing in other words.
            break;
        }
        let text = cause.to_string();
        if is_russian(&text) && !parts.iter().any(|part| part.contains(&text)) {
            parts.push(text);
        }
    }
    match parts.is_empty() {
        true => t!("внутренняя ошибка").into(),
        false => parts.join(": "),
    }
}

/// Texts for people always have Cyrillic letters in them; libraries' never do.
pub(crate) fn is_russian(text: &str) -> bool {
    text.chars()
        .any(|letter| matches!(letter, 'а'..='я' | 'А'..='Я' | 'ё' | 'Ё'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context as _;

    fn latin(text: &str) -> bool {
        text.chars().any(|letter| letter.is_ascii_alphabetic())
    }

    #[test]
    fn system_errors_are_translated_and_keep_their_code() {
        let missing = std::fs::read("no/such/file").unwrap_err();
        let text = io_text(&missing);
        assert!(
            text.starts_with("файл или папка не найдены (код "),
            "{text}"
        );
        for error in [
            ErrorKind::PermissionDenied.into(),
            ErrorKind::Other.into(),
            Error::other("some English words"),
            Error::from_raw_os_error(9999),
        ] {
            let text = io_text(&error);
            assert!(is_russian(&text) && !latin(&text), "{text}");
        }
        #[cfg(windows)]
        assert_eq!(
            io_text(&Error::from_raw_os_error(32)),
            "файл занят другой программой (код 32)"
        );
    }

    #[test]
    fn words_of_libraries_are_left_out() {
        let read = Err::<(), _>(Error::from(ErrorKind::PermissionDenied))
            .context("не удалось сохранить файл")
            .unwrap_err();
        assert_eq!(error_text(&read), "не удалось сохранить файл: нет доступа");

        let library = anyhow::anyhow!("Platform secure storage failure")
            .context("не удалось сохранить пароль");
        assert_eq!(error_text(&library), "не удалось сохранить пароль");
        assert_eq!(error_text(&anyhow::anyhow!("oops")), "внутренняя ошибка");
    }
}
