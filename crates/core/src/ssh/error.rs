//! Errors with texts a person can read. They never carry secrets.

use crate::text::io_text;
use russh::{AlgorithmKind, ChannelOpenFailure as Refusal};
use std::io;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SshError {
    #[error("{}", t!("У хоста не указан адрес"))]
    NoAddress,
    #[error("{}", t!("У хоста не указан пользователь"))]
    NoUser,
    #[error("{}", t!("Промежуточный сервер удалён или ведёт по кругу. Выбери другой в настройках хоста, \
         «Подключаться через»"))]
    NoJump,
    /// What went wrong on the way, at the host `id`.
    #[error("{}", t!("Промежуточный сервер «{name}»: {error}", name = .name, error = .error))]
    Jump {
        id: String,
        name: String,
        error: Box<SshError>,
    },
    #[error("{}", t!("Адрес «{0}» не найден. Проверь имя сервера и подключение к сети", .0))]
    HostNotFound(String),
    #[error("{}", t!("Сервер {0} отклонил соединение: порт закрыт или SSH не запущен", .0))]
    ConnectionRefused(String),
    #[error("{}", t!("Сервер {0} недоступен: {1}", .0, .1))]
    Unreachable(String, String),
    #[error("{}", t!("Сервер не ответил за {0} с", .0))]
    Timeout(u64),
    #[error("{}", t!("Подключение отменено"))]
    Cancelled,
    #[error("{}", t!("ВНИМАНИЕ: ключ сервера {host} изменился. Возможно, соединение перехватывают. \
         Новый отпечаток {algorithm} {fingerprint}. Прежний ключ записан в {known_hosts}, строка {line}. \
         Если сервер действительно переустановили, удали эту строку вручную", host = .host, algorithm = .algorithm, fingerprint = .fingerprint, known_hosts = .known_hosts, line = .line))]
    HostKeyChanged {
        host: String,
        algorithm: String,
        fingerprint: String,
        known_hosts: String,
        line: usize,
    },
    #[error("{}", t!("ОПАСНО: ключ сервера {host} ({algorithm} {fingerprint}) отозван: он помечен @revoked в {known_hosts}, строка {line}. \
         Такому ключу доверять нельзя, соединение не установлено", host = .host, algorithm = .algorithm, fingerprint = .fingerprint, known_hosts = .known_hosts, line = .line))]
    HostKeyRevoked {
        host: String,
        algorithm: String,
        fingerprint: String,
        known_hosts: String,
        line: usize,
    },
    #[error("{}", t!("Сервер предъявил сертификат вместо ключа. Boxfish не умеет проверять сертификаты серверов \
         и не принимает их на веру, поэтому соединение не установлено"))]
    HostCertificateUnsupported,
    #[error("{}", t!("Ключ сервера не подтверждён"))]
    HostKeyRejected,
    #[error("{}", t!("Не удалось прочитать или записать known_hosts: {0}", .0))]
    KnownHosts(String),
    #[error("{}", t!("Неверный пароль"))]
    WrongPassword,
    /// The store of saved secrets did not answer in time.
    #[error("{}", crate::secrets::silent_text(*.0))]
    StoreSilent(u64),
    #[error("{}", crate::secrets::refused_text())]
    StoreRefused,
    #[error("{}", t!("Сервер не принимает вход по паролю. Доступные способы: {0}", .0))]
    PasswordNotAllowed(String),
    #[error("{}", t!("Сервер не принимает вход по ключу. Доступные способы: {0}", .0))]
    KeyNotAllowed(String),
    #[error("{}", t!("Ключ не подошёл: сервер его не принял"))]
    KeyRejected,
    #[error("{}", t!("Не найден ни один ключ. Укажи файл ключа в настройках хоста"))]
    NoKeys,
    #[error("{}", t!("Файл ключа не найден: {0}", .0))]
    KeyNotFound(String),
    #[error("{}", t!("Ключ {0} зашифрован, нужен пароль ключа", .0))]
    KeyEncrypted(String),
    #[error("{}", t!("Пароль не подошёл к ключу {0}", .0))]
    WrongPassphrase(String),
    #[error("{}", t!("Не удалось прочитать ключ {0}: {1}", .0, .1))]
    KeyUnreadable(String, String),
    /// The host points at a kept key that is no more.
    #[error("{}", t!("Ключ этого хоста удалён из Boxfish. Выбери другой в настройках хоста"))]
    KeptKeyGone,
    /// Signing in with a key alone, to check it, was not enough.
    #[error("{}", t!("Сервер принял ключ, но просит ещё один шаг входа"))]
    KeyNeedsMore,
    #[error("{}", t!("Сервер пускает без проверки, поэтому вход по ключу проверить нельзя"))]
    KeyUnchecked,
    /// Installing a key needs a POSIX shell.
    #[error("{}", t!("Этот сервер не поддерживается: на нём нет POSIX-оболочки (sh), добавь открытый ключ вручную"))]
    InstallUnsupported,
    #[error("{}", t!("Открытый ключ не записан: {0}", .0))]
    InstallFailed(String),
    #[error("{}", t!("Сервер отклонил вход"))]
    AuthFailed,
    #[error("{}", t!("Соединение разорвано: {0}", .0))]
    Disconnected(String),
    #[error("{}", t!("Сервер не открыл канал: {0}", .0))]
    ChannelRefused(String),
    #[error("{}", t!("Команда не завершилась за {0} с", .0))]
    CommandTimeout(u64),
    #[error("{}", t!("Порт {0} на этом компьютере уже занят", .0))]
    PortInUse(u16),
    #[error("{}", t!("Нет такого файла или папки: {0}", .0))]
    NotFound(String),
    #[error("{}", t!("Нет прав: {0}", .0))]
    PermissionDenied(String),
    #[error("{}", t!("Файл {0} нельзя сохранить безопасно: рядом с ним не создать временный файл или не сохранить владельца. \
         Запись прямо в файл при обрыве связи оставит его неполным", .0))]
    WouldOverwriteInPlace(String),
    /// The name was free when the transfer began and is taken now.
    #[error("{}", t!("Пока шла передача, появился файл «{0}». Он не тронут", .0))]
    Appeared(String),
    #[error("{}", t!("Файл слишком большой: {size} байт при пределе {limit}", size = .size, limit = .limit))]
    TooLarge { size: u64, limit: u64 },
    #[error("{}", t!("Ошибка SFTP: {0}", .0))]
    Sftp(String),
    #[error("{}", t!("Ошибка на этом компьютере: {0}", .0))]
    Local(String),
    #[error("{}", t!("Ошибка SSH: {0}", .0))]
    Protocol(String),
}

impl SshError {
    pub(crate) fn closed() -> Self {
        Self::Disconnected(t!("соединение закрыто").into())
    }

    /// Whether the network or the server's absence is to blame, so that the
    /// same attempt may succeed later.
    pub fn may_pass(&self) -> bool {
        match self {
            Self::Jump { error, .. } => error.may_pass(),
            Self::HostNotFound(_)
            | Self::ConnectionRefused(_)
            | Self::Unreachable(..)
            | Self::Timeout(_)
            | Self::Disconnected(_) => true,
            _ => false,
        }
    }

    /// The store of saved secrets kept its own back, on this host or on the
    /// way to it. The person is needed at this computer.
    pub fn is_of_store(&self) -> bool {
        match self {
            Self::Jump { error, .. } => error.is_of_store(),
            Self::StoreSilent(_) | Self::StoreRefused => true,
            _ => false,
        }
    }

    pub(crate) fn local(error: io::Error) -> Self {
        Self::Local(io_text(&error))
    }
}

pub(crate) fn from_io(error: &io::Error) -> SshError {
    use io::ErrorKind::*;
    SshError::Disconnected(match error.kind() {
        ConnectionReset | ConnectionAborted | BrokenPipe | UnexpectedEof => {
            t!("сервер или сеть оборвали соединение").into()
        }
        TimedOut => t!("сервер перестал отвечать").into(),
        _ => io_text(error),
    })
}

/// The text of an SSH library error. The library speaks English, so its own
/// words go to the connection log, see [`Life::translate`].
///
/// [`Life::translate`]: super::session::Life::translate
pub(crate) fn from_russh(error: &russh::Error) -> SshError {
    use russh::Error::*;
    let protocol = |text: &str| SshError::Protocol(text.into());
    match error {
        IO(error) => from_io(error),
        HUP => SshError::Disconnected(t!("сервер закрыл соединение").into()),
        KeepaliveTimeout | ConnectionTimeout | InactivityTimeout | Elapsed(_) => {
            SshError::Disconnected(t!("сервер перестал отвечать").into())
        }
        Disconnect | SendError | RecvError => SshError::closed(),
        Version => protocol(t!("сервер ответил не по протоколу SSH")),
        NoCommonAlgo { kind, .. } => {
            let what = match kind {
                AlgorithmKind::Kex => t!("обмена ключами"),
                AlgorithmKind::Key => t!("ключа сервера"),
                AlgorithmKind::Cipher => t!("шифрования"),
                AlgorithmKind::Compression => t!("сжатия"),
                AlgorithmKind::Mac => t!("проверки целостности"),
            };
            SshError::Protocol(t!("нет общих с сервером алгоритмов {what}", what = what))
        }
        ChannelOpenFailure(reason) => SshError::ChannelRefused(match reason {
            Refusal::AdministrativelyProhibited => t!("это запрещено настройками сервера").into(),
            Refusal::ConnectFailed => t!("сервер не смог подключиться к цели").into(),
            Refusal::UnknownChannelType => t!("сервер не знает такого вида канала").into(),
            Refusal::ResourceShortage => t!("на сервере не хватает ресурсов").into(),
            Refusal::Other { code, .. } => t!("сервер отказал (код {code})", code = code),
        }),
        UnknownKey => SshError::HostKeyRejected,
        NoAuthMethod | UnsupportedAuthMethod => {
            protocol(t!("сервер не предложил подходящего способа входа"))
        }
        NotAuthenticated => protocol(t!("вход на сервер не завершён")),
        KexInit | Kex | StrictKeyExchangeViolation { .. } => {
            protocol(t!("не удалось договориться с сервером о шифровании"))
        }
        WrongServerSig => protocol(t!("сервер не доказал, что владеет своим ключом")),
        PacketAuth | DecryptionError => {
            protocol(t!("данные от сервера повреждены или подменены по пути"))
        }
        RequestDenied => protocol(t!("сервер отказал в запросе")),
        WrongChannel => protocol(t!("канал уже закрыт")),
        CouldNotReadKey | Keys(_) | SshKey(_) => protocol(t!("ключ не удалось прочитать")),
        Signature(_) => protocol(t!("не удалось подписать запрос ключом")),
        // The rest is a server or a library that broke the protocol.
        _ => protocol(t!("сервер прислал неожиданный ответ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::is_russian;

    #[test]
    fn library_errors_are_shown_in_russian() {
        use russh::Error as E;
        let algorithms = [
            AlgorithmKind::Kex,
            AlgorithmKind::Key,
            AlgorithmKind::Cipher,
            AlgorithmKind::Compression,
            AlgorithmKind::Mac,
        ]
        .map(|kind| E::NoCommonAlgo {
            kind,
            ours: vec!["ours".into()],
            theirs: vec!["theirs".into()],
        });
        let refusals = [
            Refusal::AdministrativelyProhibited,
            Refusal::ConnectFailed,
            Refusal::UnknownChannelType,
            Refusal::ResourceShortage,
            Refusal::Other {
                code: 7,
                reason: "Unknown code 7".into(),
            },
        ]
        .map(E::ChannelOpenFailure);
        let rest = [
            E::CouldNotReadKey,
            E::KexInit,
            E::UnknownAlgo,
            E::Version,
            E::Kex,
            E::PacketAuth,
            E::Inconsistent,
            E::NotAuthenticated,
            E::UnsupportedAuthMethod,
            E::IndexOutOfBounds,
            E::UnknownKey,
            E::WrongServerSig,
            E::PacketSize(9),
            E::WrongChannel,
            E::Disconnect,
            E::HUP,
            E::ConnectionTimeout,
            E::KeepaliveTimeout,
            E::InactivityTimeout,
            E::NoAuthMethod,
            E::SendError,
            E::Pending,
            E::DecryptionError,
            E::RequestDenied,
            E::Keys(russh::keys::Error::AgentFailure),
            E::IO(io::Error::other("something odd")),
            E::IO(io::ErrorKind::ConnectionReset.into()),
            E::InvalidConfig("bad config".into()),
            E::RecvError,
        ];
        for error in algorithms.into_iter().chain(refusals).chain(rest) {
            let shown = from_russh(&error).to_string();
            // The only Latin word allowed is the name of the protocol.
            assert!(is_russian(&shown.replace("SSH", "")), "{error:?}: {shown}");
        }
        assert_eq!(
            from_russh(&E::NoAuthMethod).to_string(),
            "Ошибка SSH: сервер не предложил подходящего способа входа"
        );
    }
}
