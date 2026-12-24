// SPDX-License-Identifier: MPL-2.0
import CryptoKit
import Foundation
import LocalAuthentication
import Security
import UIKit

/// Canonical `<Application_Support>/macrodoc/` root with `NSURLIsExcludedFromBackupKey = true`.
/// `vault/` and `outbox_spool/` ALWAYS live inside the main app sandbox (never in App Groups).
public struct VaultStorageRoots: Sendable {
    public let macrodocRoot: URL
    public let vaultRoot: URL
    public let outboxRoot: URL
    public let stagedIngressRoot: URL
    public let modelsRoot: URL
    public let sharedGroupContainer: URL?

    public static func initialize() throws -> VaultStorageRoots {
        let fm = FileManager.default
        let appSupport = try fm.url(
            for: .applicationSupportDirectory,
            in: .userDomainMask,
            appropriateFor: nil,
            create: true
        )
        var macrodocRoot = appSupport.appendingPathComponent("macrodoc", isDirectory: true)
        let subdirs = [
            "vault/db",
            "vault/cas/sha256",
            "vault/staging",
            "outbox_spool/jobs",
            "staged_ingress",
            "git_cache",
            "models",
        ]
        for rel in subdirs {
            let dirURL = macrodocRoot.appendingPathComponent(rel, isDirectory: true)
            let protection: FileProtectionType =
                rel.hasPrefix("vault")
                ? .complete
                : .completeUntilFirstUserAuthentication
            try fm.createDirectory(
                at: dirURL,
                withIntermediateDirectories: true,
                attributes: [.protectionKey: protection]
            )
            try? fm.setAttributes([.protectionKey: protection], ofItemAtPath: dirURL.path)
        }
        try? fm.setAttributes(
            [.protectionKey: FileProtectionType.complete],
            ofItemAtPath: macrodocRoot.appendingPathComponent("vault", isDirectory: true).path
        )
        try? fm.setAttributes(
            [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication],
            ofItemAtPath: macrodocRoot.appendingPathComponent("outbox_spool", isDirectory: true).path
        )
        try? fm.setAttributes(
            [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication],
            ofItemAtPath: macrodocRoot.appendingPathComponent("staged_ingress", isDirectory: true).path
        )

        // Exclude entire vault hierarchy from iCloud / D2D backup.
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try macrodocRoot.setResourceValues(values)

        var sharedContainer: URL?
        if let groupId = Bundle.main.object(forInfoDictionaryKey: "MacrodocAppGroupIdentifier") as? String,
            !groupId.isEmpty,
            let groupURL = fm.containerURL(forSecurityApplicationGroupIdentifier: groupId)
        {
            var groupIngress = groupURL.appendingPathComponent("staged_ingress", isDirectory: true)
            try? fm.createDirectory(
                at: groupIngress,
                withIntermediateDirectories: true,
                attributes: [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication]
            )
            try? fm.setAttributes(
                [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication],
                ofItemAtPath: groupIngress.path
            )
            var groupRes = URLResourceValues()
            groupRes.isExcludedFromBackup = true
            try? groupIngress.setResourceValues(groupRes)
            sharedContainer = groupURL
        }

        return VaultStorageRoots(
            macrodocRoot: macrodocRoot,
            vaultRoot: macrodocRoot.appendingPathComponent("vault", isDirectory: true),
            outboxRoot: macrodocRoot.appendingPathComponent("outbox_spool", isDirectory: true),
            stagedIngressRoot: (sharedContainer ?? macrodocRoot).appendingPathComponent(
                "staged_ingress", isDirectory: true),
            modelsRoot: macrodocRoot.appendingPathComponent("models", isDirectory: true),
            sharedGroupContainer: sharedContainer
        )
    }

    public var ingressPublicKeyURL: URL {
        stagedIngressRoot.appendingPathComponent("pk_ingress.pub", isDirectory: false)
    }

    public var vaultUUIDURL: URL {
        macrodocRoot.appendingPathComponent("vault_uuid.txt", isDirectory: false)
    }

    public var viewTmpRoot: URL {
        vaultRoot.appendingPathComponent("view_tmp", isDirectory: true)
    }

    public var cleanShareRoot: URL {
        vaultRoot.appendingPathComponent("clean_share", isDirectory: true)
    }
}

/// Runtime inspection of sideload, `LiveContainer`, and `BGTaskScheduler` entitlements.
public struct SideloadEnvironment: Sendable {
    public let isSideloadBuild: Bool
    public let isLiveContainerExperimental: Bool
    public let permittedBGTaskIdentifiers: [String]

    public static func detect() -> SideloadEnvironment {
        let variant = (Bundle.main.object(forInfoDictionaryKey: "MacrodocBuildVariant") as? String) ?? "full"
        let isSideload = (variant == "sideload")
        let bundlePath = Bundle.main.bundlePath
        let isLiveContainer =
            bundlePath.contains("LiveContainer")
            || NSClassFromString("LCSharedUtils") != nil
            || ProcessInfo.processInfo.environment["LC_HOME_PATH"] != nil
        let bgIds =
            (Bundle.main.object(forInfoDictionaryKey: "BGTaskSchedulerPermittedIdentifiers") as? [String])
            ?? []
        return SideloadEnvironment(
            isSideloadBuild: isSideload,
            isLiveContainerExperimental: isLiveContainer,
            permittedBGTaskIdentifiers: bgIds
        )
    }
}

public enum KeystoreError: Error, LocalizedError {
    case keychainMissingItem
    case keychainFailure(OSStatus)
    case recoveryKeyInvalid
    case backupCorrupted
    case secureEnclaveUnavailable

    public var errorDescription: String? {
        switch self {
        case .keychainMissingItem:
            return "Vault key missing from Keychain (errSecItemNotFound -25300). Restore with KEK_recovery."
        case .keychainFailure(let status):
            return "Keychain operation failed with OSStatus \(status)."
        case .recoveryKeyInvalid:
            return "KEK_recovery must be a 64-character hex string (256-bit)."
        case .backupCorrupted:
            return "Encrypted .mdocbackup payload failed authentication."
        case .secureEnclaveUnavailable:
            return "Secure Enclave hardware P-256 unavailable."
        }
    }
}

public struct PackPairingConfig: Codable, Equatable, Sendable {
    public var catalogUrl: String
    public var pubkeyMinisign: String

    public init(catalogUrl: String, pubkeyMinisign: String) {
        self.catalogUrl = catalogUrl
        self.pubkeyMinisign = pubkeyMinisign
    }
}

/// Hardware-backed iOS 27 Keystore bridge:
/// - `SecureEnclave.P256` ECIES key-wrapping (`KEK_vault`).
/// - Strict `kSecAttrService = "com.sealambda.macrodoc.v1.<vault_uuid>"` namespacing.
/// - Omits `kSecAttrAccessGroup` on `Macrodoc-Sideload`.
/// - Derives `SK_ingress`/`PK_ingress` deterministically from `K_vault` in memory upon unlock.
/// - `0 s` screen-lock wipe + `15 s` unlocked app-switch grace.
/// - Opt-in `KEK_recovery` + `.mdocbackup` (`MDOCBAK1` `tar+zstd+HPKE`/`MDOCSTR2`) recovery.
@MainActor
public final class IosKeystoreBridge: ObservableObject {
    public let roots: VaultStorageRoots
    public let environment: SideloadEnvironment
    public private(set) var vaultUUID: String
    public private(set) var keychainService: String

    @Published public private(set) var isUnlocked: Bool = false
    @Published public private(set) var recoveryConfigured: Bool = false
    @Published public private(set) var needsRecoveryPrompt: Bool = false
    @Published public private(set) var lastKeystoreNotice: String?

    private var kVaultBytes: Data?
    private var kOutboxBytes: Data?
    private var appSwitchGraceTask: Task<Void, Never>?
    private var didCancelLegacyOutboxJobs: Bool = false
    private var willLockHandlers: [UUID: @MainActor () -> Void] = [:]

    private static let kVaultAccount = "k_vault_wrapped_v1"
    private static let kOutboxAccount = "kek_outbox_v1"
    private static let syncTargetsAccount = "sync_targets_json_v1"
    private static let packPairingAccount = "pack_pairing_config_v1"
    private static let sepWrapKeyAccount = "sep_wrap_p256_repr_v1"

    public init(roots: VaultStorageRoots, environment: SideloadEnvironment = .detect()) {
        self.roots = roots
        self.environment = environment

        let uuid: String
        if let existing = try? String(contentsOf: roots.vaultUUIDURL, encoding: .utf8)
            .trimmingCharacters(in: .whitespacesAndNewlines),
            !existing.isEmpty
        {
            uuid = existing
        } else {
            let fresh = UUID().uuidString.lowercased()
            try? fresh.write(to: roots.vaultUUIDURL, atomically: true, encoding: .utf8)
            uuid = fresh
        }
        self.vaultUUID = uuid
        self.keychainService = "com.sealambda.macrodoc.v1.\(uuid)"

        self.recoveryConfigured = UserDefaults.standard.bool(forKey: "macrodoc.recovery.configured.\(uuid)")
        registerLifecycleObservers()
    }

    // MARK: - Lock Lifecycle (0s screen-lock wipe / 15s unlocked grace)

    private func registerLifecycleObservers() {
        let nc = NotificationCenter.default
        nc.addObserver(
            forName: UIApplication.protectedDataWillBecomeUnavailableNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.lockVaultImmediately()
            }
        }
        nc.addObserver(
            forName: UIScene.didEnterBackgroundNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.beginUnlockedGraceCountdown()
            }
        }
        nc.addObserver(
            forName: UIScene.didActivateNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.cancelUnlockedGraceCountdown()
            }
        }
    }

    /// 0-second immediate zero-wipe on screen lock.
    public func lockVaultImmediately() {
        appSwitchGraceTask?.cancel()
        appSwitchGraceTask = nil
        for handler in willLockHandlers.values {
            handler()
        }
        sweepEphemeralViewAndShareFiles()
        wipeSensitiveBuffer(&kVaultBytes)
        isUnlocked = false
        try? macrodocControlLockVault(vaultRoot: roots.vaultRoot.path)
    }

    /// 15-second grace timer on unlocked app-switch.
    public func beginUnlockedGraceCountdown() {
        guard isUnlocked else { return }
        appSwitchGraceTask?.cancel()
        appSwitchGraceTask = Task { @MainActor [weak self] in
            do {
                try await Task.sleep(for: .seconds(15))
            } catch {
                return
            }
            self?.lockVaultImmediately()
        }
    }

    public func cancelUnlockedGraceCountdown() {
        appSwitchGraceTask?.cancel()
        appSwitchGraceTask = nil
    }

    // MARK: - Unlock / Initialize Hardware Keys & HPKE Ingress Drain

    public func unlockOrProvisionVault() {
        do {
            var unwrapped: Data
            if let wrapped = try loadKeychainData(account: Self.kVaultAccount) {
                unwrapped = try unwrapWithSecureEnclave(wrapped: wrapped)
            } else {
                // Distinguish fresh vault from rotated-signer Keychain loss (-25300).
                let dbPath = roots.vaultRoot.appendingPathComponent("db/macrodoc.sqlite").path
                if FileManager.default.fileExists(atPath: dbPath) {
                    needsRecoveryPrompt = true
                    isUnlocked = false
                    lastKeystoreNotice = KeystoreError.keychainMissingItem.localizedDescription
                    return
                }
                let freshKey = try Self.randomBytes32()
                let wrapped = try wrapWithSecureEnclave(plaintextKey: freshKey)
                try saveKeychainData(
                    wrapped,
                    account: Self.kVaultAccount,
                    accessible: kSecAttrAccessibleWhenUnlockedThisDeviceOnly
                )
                unwrapped = freshKey
            }

            let status = try macrodocControlUnlockVault(
                vaultRoot: roots.vaultRoot.path,
                vaultUuidHex: vaultUUID,
                kVaultBytes: Data(unwrapped)
            )
            let kekOutbox = try ensureAfuOutboxKey()
            try macrodocControlOpenOutbox(
                outboxRoot: roots.outboxRoot.path,
                kekOutboxDbKeyBytes: Data(kekOutbox)
            )
            cancelLegacyPlaceholderOutboxJobsOnce()

            kVaultBytes = unwrapped
            needsRecoveryPrompt = false
            isUnlocked = true
            if status.recoveryConfigured {
                recoveryConfigured = true
            }
            _ = try? cacheIngressPublicKeyIfUnlocked()
            let drained = drainHpkeIngressIfUnlocked()
            lastKeystoreNotice = drained > 0 ? "Drained \(drained) HPKE ingress item(s) into vault." : nil
        } catch KeystoreError.keychainMissingItem {
            needsRecoveryPrompt = true
            isUnlocked = false
            lastKeystoreNotice = KeystoreError.keychainMissingItem.localizedDescription
        } catch {
            isUnlocked = false
            lastKeystoreNotice = error.localizedDescription
        }
    }

    @discardableResult
    public func drainHpkeIngressIfUnlocked() -> UInt32 {
        guard isUnlocked else {
            return 0
        }
        let stagedCount =
            (try? macrodocControlDrainHpkeIngressDir(
                vaultRoot: roots.vaultRoot.path,
                outboxRoot: roots.outboxRoot.path,
                ingressDir: roots.stagedIngressRoot.path
            )) ?? 0
        let defaultCount =
            (try? macrodocControlDrainHpkeIngress(
                vaultRoot: roots.vaultRoot.path,
                outboxRoot: roots.outboxRoot.path
            )) ?? 0
        return stagedCount + defaultCount
    }

    public func ensureAfuOutboxKey() throws -> Data {
        if let cached = kOutboxBytes { return cached }
        if let existing = try loadKeychainData(account: Self.kOutboxAccount) {
            kOutboxBytes = existing
            return existing
        }
        let kek = try Self.randomBytes32()
        try saveKeychainData(
            kek,
            account: Self.kOutboxAccount,
            accessible: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        )
        kOutboxBytes = kek
        return kek
    }

    public func ensureOutboxOpen() throws {
        let kek = try ensureAfuOutboxKey()
        try macrodocControlOpenOutbox(
            outboxRoot: roots.outboxRoot.path,
            kekOutboxDbKeyBytes: Data(kek)
        )
        cancelLegacyPlaceholderOutboxJobsOnce()
    }

    /// Caches `PK_ingress` on disk (excluded from backup) for pre-unlock ShareExtension sealing.
    @discardableResult
    public func cacheIngressPublicKeyIfUnlocked() throws -> Data {
        let pk32 = try macrodocControlIngressPublicKey(vaultRoot: roots.vaultRoot.path)
        let existingPk = try? Data(contentsOf: roots.ingressPublicKeyURL)
        if existingPk != pk32 {
            try pk32.write(to: roots.ingressPublicKeyURL, options: .atomic)
            var rv = URLResourceValues()
            rv.isExcludedFromBackup = true
            var pkURL = roots.ingressPublicKeyURL
            try? pkURL.setResourceValues(rv)
        }
        return pk32
    }

    // MARK: - Sync Target Secrets in Keychain

    public func saveSyncTargetsJson(_ json: String) throws {
        let data = Data(json.utf8)
        try saveKeychainData(
            data,
            account: Self.syncTargetsAccount,
            accessible: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        )
    }

    public func loadSyncTargetsJson() -> String {
        guard let data = try? loadKeychainData(account: Self.syncTargetsAccount),
            let str = String(data: data, encoding: .utf8),
            !str.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        else {
            return "[]"
        }
        return str
    }

    // MARK: - Model Pack LAN Pairing Config in Keychain (`kSecAttrAccessGroup` omitted on sideload)

    public func savePackPairingConfig(catalogUrl: String, pubkeyMinisign: String) throws {
        let config = PackPairingConfig(
            catalogUrl: catalogUrl.trimmingCharacters(in: .whitespacesAndNewlines),
            pubkeyMinisign: pubkeyMinisign.trimmingCharacters(in: .whitespacesAndNewlines)
        )
        let data = try JSONEncoder().encode(config)
        try saveKeychainData(
            data,
            account: Self.packPairingAccount,
            accessible: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        )
    }

    public func loadPackPairingConfig() -> PackPairingConfig? {
        guard let data = try? loadKeychainData(account: Self.packPairingAccount),
            let config = try? JSONDecoder().decode(PackPairingConfig.self, from: data)
        else {
            return nil
        }
        return config
    }

    // MARK: - Emergency Recovery (`KEK_recovery` + `MDOCBAK1` `.mdocbackup`)

    public func generateRecoveryKeyHex() throws -> String {
        let bytes = try Self.randomBytes32()
        return bytes.map { String(format: "%02x", $0) }.joined()
    }

    public func exportEncryptedBackup(to destinationURL: URL, recoveryKeyHex: String) throws {
        guard decodeHex256(recoveryKeyHex) != nil else {
            throw KeystoreError.recoveryKeyInvalid
        }
        if !isUnlocked {
            unlockOrProvisionVault()
        }
        guard isUnlocked else {
            throw KeystoreError.keychainMissingItem
        }

        try macrodocControlExportRecoveryBackup(
            vaultRoot: roots.vaultRoot.path,
            kekRecoveryHex: recoveryKeyHex.trimmingCharacters(in: .whitespacesAndNewlines),
            outPath: destinationURL.path
        )

        var rv = URLResourceValues()
        rv.isExcludedFromBackup = true
        var mutableURL = destinationURL
        try? mutableURL.setResourceValues(rv)

        recoveryConfigured = true
        UserDefaults.standard.set(true, forKey: "macrodoc.recovery.configured.\(vaultUUID)")
    }

    public func restoreFromRecoveryBackup(at backupURL: URL, recoveryKeyHex: String) throws {
        guard decodeHex256(recoveryKeyHex) != nil else {
            throw KeystoreError.recoveryKeyInvalid
        }
        let meta = try macrodocControlRestoreRecoveryBackup(
            vaultRoot: roots.vaultRoot.path,
            kekRecoveryHex: recoveryKeyHex.trimmingCharacters(in: .whitespacesAndNewlines),
            backupPath: backupURL.path
        )
        guard meta.kVaultBytes.count == 32 else {
            throw KeystoreError.backupCorrupted
        }

        // Persist and adopt the restored vault UUID BEFORE saving K_vault into Keychain so
        // cold-launch unlock queries the matching `kSecAttrService = com.sealambda.macrodoc.v1.<uuid>`.
        let restoredUuid = meta.vaultUuidHex.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !restoredUuid.isEmpty else {
            throw KeystoreError.backupCorrupted
        }
        try Data(restoredUuid.utf8).write(
            to: roots.vaultUUIDURL,
            options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication]
        )
        self.vaultUUID = restoredUuid
        self.keychainService = "com.sealambda.macrodoc.v1.\(restoredUuid)"

        let wrapped = try wrapWithSecureEnclave(plaintextKey: meta.kVaultBytes)
        try saveKeychainData(
            wrapped,
            account: Self.kVaultAccount,
            accessible: kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        )
        _ = try macrodocControlUnlockVault(
            vaultRoot: roots.vaultRoot.path,
            vaultUuidHex: restoredUuid,
            kVaultBytes: Data(meta.kVaultBytes)
        )
        try ensureOutboxOpen()

        kVaultBytes = meta.kVaultBytes
        needsRecoveryPrompt = false
        isUnlocked = true
        recoveryConfigured = true
        UserDefaults.standard.set(true, forKey: "macrodoc.recovery.configured.\(restoredUuid)")
        _ = try? cacheIngressPublicKeyIfUnlocked()
        lastKeystoreNotice = "Restored MDOCBAK1 backup (\(meta.casBlobCount) CAS blob(s))."
    }

    /// Verifies that bundled `SQLCipher` rejects a wrong vault key without symbol collision.
    public static func verifyBundledSqlcipherRejectsWrongKey() -> Bool {
        let fm = FileManager.default
        let tmpRoot = fm.temporaryDirectory.appendingPathComponent(
            "sqlcipher-check-\(UUID().uuidString)", isDirectory: true)
        defer { try? fm.removeItem(at: tmpRoot) }
        do {
            try fm.createDirectory(
                at: tmpRoot.appendingPathComponent("db", isDirectory: true), withIntermediateDirectories: true
            )
            let uuidHex = "0123456789abcdef0123456789abcdef"
            let keyA = Data(repeating: 0x11, count: 32)
            let keyB = Data(repeating: 0x22, count: 32)
            _ = try macrodocControlUnlockVault(
                vaultRoot: tmpRoot.path, vaultUuidHex: uuidHex, kVaultBytes: keyA)
            try macrodocControlLockVault(vaultRoot: tmpRoot.path)
            do {
                _ = try macrodocControlUnlockVault(
                    vaultRoot: tmpRoot.path, vaultUuidHex: uuidHex, kVaultBytes: keyB)
                return false
            } catch {
                return true
            }
        } catch {
            return false
        }
    }

    // MARK: - Private SEP / Keychain Helpers

    private static func randomBytes32() throws -> Data {
        var bytes = Data(count: 32)
        let rc = bytes.withUnsafeMutableBytes { buf -> OSStatus in
            guard let base = buf.baseAddress else { return errSecAllocate }
            return SecRandomCopyBytes(kSecRandomDefault, 32, base)
        }
        guard rc == errSecSuccess else { throw KeystoreError.keychainFailure(rc) }
        return bytes
    }

    private func loadOrCreateSepWrappingKey() throws -> SecureEnclave.P256.KeyAgreement.PrivateKey {
        if let repr = try loadKeychainData(account: Self.sepWrapKeyAccount) {
            return try SecureEnclave.P256.KeyAgreement.PrivateKey(dataRepresentation: repr)
        }
        guard SecureEnclave.isAvailable else {
            throw KeystoreError.secureEnclaveUnavailable
        }
        // `.userPresence` makes every unwrap of `K_vault` require Face ID / Touch ID or the passcode.
        guard
            let ac = SecAccessControlCreateWithFlags(
                nil,
                kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
                [.privateKeyUsage, .userPresence],
                nil
            )
        else {
            throw KeystoreError.keychainFailure(errSecParam)
        }
        let key = try SecureEnclave.P256.KeyAgreement.PrivateKey(accessControl: ac)
        try saveKeychainData(
            key.dataRepresentation,
            account: Self.sepWrapKeyAccount,
            accessible: kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        )
        return key
    }

    /// Wraps `K_vault` to the Secure Enclave key; throws when no Secure Enclave is available
    /// rather than storing the key unwrapped.
    private func wrapWithSecureEnclave(plaintextKey: Data) throws -> Data {
        let sepKey = try loadOrCreateSepWrappingKey()
        let ephemeral = P256.KeyAgreement.PrivateKey()
        let shared = try ephemeral.sharedSecretFromKeyAgreement(with: sepKey.publicKey)
        let sym = shared.hkdfDerivedSymmetricKey(
            using: SHA256.self,
            salt: Data("macrodoc.v1.sepwrap".utf8),
            sharedInfo: Data(vaultUUID.utf8),
            outputByteCount: 32
        )
        let sealed = try ChaChaPoly.seal(plaintextKey, using: sym)
        var blob = Data([0x01])  // v1 SEP-ECIES
        blob.append(ephemeral.publicKey.rawRepresentation)
        blob.append(sealed.combined)
        return blob
    }

    private func unwrapWithSecureEnclave(wrapped: Data) throws -> Data {
        guard wrapped.first == 0x01, wrapped.count > 1 + 64 + 28 else {
            throw KeystoreError.backupCorrupted
        }
        let sepKey = try loadOrCreateSepWrappingKey()
        let ephRaw = wrapped[1..<65]
        let boxData = wrapped[65...]
        let ephPub = try P256.KeyAgreement.PublicKey(rawRepresentation: ephRaw)
        let shared = try sepKey.sharedSecretFromKeyAgreement(with: ephPub)
        let sym = shared.hkdfDerivedSymmetricKey(
            using: SHA256.self,
            salt: Data("macrodoc.v1.sepwrap".utf8),
            sharedInfo: Data(vaultUUID.utf8),
            outputByteCount: 32
        )
        let box = try ChaChaPoly.SealedBox(combined: boxData)
        return try ChaChaPoly.open(box, using: sym)
    }

    private func baseKeychainQuery(account: String) -> [String: Any] {
        // Strict service namespacing; omit `kSecAttrAccessGroup` on sideload.
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: keychainService,
            kSecAttrAccount as String: account,
        ]
    }

    private func loadKeychainData(account: String) throws -> Data? {
        var query = baseKeychainQuery(account: account)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: AnyObject?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        if status == errSecItemNotFound {
            return nil
        }
        guard status == errSecSuccess else {
            throw KeystoreError.keychainFailure(status)
        }
        return result as? Data
    }

    private func saveKeychainData(_ data: Data, account: String, accessible: CFString) throws {
        var query = baseKeychainQuery(account: account)
        SecItemDelete(query as CFDictionary)
        query[kSecValueData as String] = data
        query[kSecAttrAccessible as String] = accessible
        let status = SecItemAdd(query as CFDictionary, nil)
        guard status == errSecSuccess else {
            throw KeystoreError.keychainFailure(status)
        }
    }

    private func wipeSensitiveBuffer(_ buffer: inout Data?) {
        // Zero-wipe in place without copy-on-write duplication via `memset_s` (not dead-store elidable).
        buffer?.withUnsafeMutableBytes { raw in
            if let ptr = raw.baseAddress, raw.count > 0 {
                _ = memset_s(ptr, raw.count, 0, raw.count)
            }
        }
        buffer = nil
    }

    private func decodeHex256(_ hex: String) -> Data? {
        let cleaned = hex.trimmingCharacters(in: .whitespacesAndNewlines)
        guard cleaned.count == 64 else { return nil }
        var out = Data(capacity: 32)
        var idx = cleaned.startIndex
        while idx < cleaned.endIndex {
            let next = cleaned.index(idx, offsetBy: 2)
            guard let byte = UInt8(cleaned[idx..<next], radix: 16) else { return nil }
            out.append(byte)
            idx = next
        }
        return out
    }
}

extension IosKeystoreBridge {
    /// Registers a synchronous `@MainActor` teardown hook run *before* `macrodocControlLockVault`,
    /// so views can drop decrypted data and files.
    public func addWillLockHandler(_ handler: @escaping @MainActor () -> Void) -> UUID {
        let token = UUID()
        willLockHandlers[token] = handler
        return token
    }

    public func removeWillLockHandler(_ token: UUID) {
        willLockHandlers.removeValue(forKey: token)
    }

    /// Removes any ephemeral decrypted viewer (`view_tmp/`) and pre-share (`clean_share/`) directories.
    public func sweepEphemeralViewAndShareFiles() {
        let fm = FileManager.default
        let targets = [
            roots.viewTmpRoot,
            roots.cleanShareRoot,
            roots.macrodocRoot.appendingPathComponent("view_tmp", isDirectory: true),
            roots.macrodocRoot.appendingPathComponent("clean_share", isDirectory: true),
        ]
        for dir in targets where fm.fileExists(atPath: dir.path) {
            try? fm.removeItem(at: dir)
        }
    }

    /// Non-fatally cancels legacy placeholder outbox jobs created by pre-local-first shells.
    public func cancelLegacyPlaceholderOutboxJobsOnce() {
        guard !didCancelLegacyOutboxJobs else { return }
        didCancelLegacyOutboxJobs = true
        _ = try? macrodocControlCancelLegacyPlaceholderOutboxJobs(outboxRoot: roots.outboxRoot.path)
    }
}
