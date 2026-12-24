// SPDX-License-Identifier: MPL-2.0
import BackgroundTasks
import Network
import SwiftUI
import UIKit
import os

public struct SyncTargetEntry: Codable, Equatable, Sendable {
    public var targetId: String
    public var kind: String
    public var baseUrl: String
    public var authToken: String
    public var transport: String
    public var repoUrl: String
    public var branchRef: String

    enum CodingKeys: String, CodingKey {
        case targetId = "target_id"
        case kind
        case baseUrl = "base_url"
        case authToken = "auth_token"
        case transport
        case repoUrl = "repo_url"
        case branchRef = "branch_ref"
    }

    public init(
        targetId: String = "default-paperless",
        kind: String = "paperless_ngx",
        baseUrl: String = "",
        authToken: String = "",
        transport: String = "smart_http",
        repoUrl: String = "",
        branchRef: String = "refs/heads/main"
    ) {
        self.targetId = targetId
        self.kind = kind
        self.baseUrl = baseUrl
        self.authToken = authToken
        self.transport = transport
        self.repoUrl = repoUrl
        self.branchRef = branchRef
    }

    public var isConfigured: Bool {
        let cleanId = targetId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanId.isEmpty else { return false }
        if kind == "git_inbox" {
            return !repoUrl.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        }
        return !baseUrl.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }
}

/// In-process background outbox scheduler (`rustls`, `nsurlsessiond` hard-disabled).
/// Reads `BGTaskSchedulerPermittedIdentifiers` from `Info.plist` at runtime
/// and disables `BGTaskScheduler` reliance when running inside `LiveContainer`.
@MainActor
public final class SyncScheduler: ObservableObject {
    public let roots: VaultStorageRoots
    public let environment: SideloadEnvironment
    public let keystore: IosKeystoreBridge

    @Published public private(set) var outboxJobs: [FfiSyncJobSummary] = []
    @Published public private(set) var modelPacks: [FfiModelPackStatus] = []
    @Published public var packCatalogUrl: String = ""
    @Published public var packPubkeyMinisign: String = ""
    @Published public internal(set) var lanCatalogEntries: [FfiLanPackCatalogEntry] = []
    @Published public internal(set) var stagedUsbPackBundles: [StagedPackBundle] = []
    @Published public internal(set) var isPackBusy: Bool = false
    @Published public var packStatusNotice: String = ""
    @Published public private(set) var isConnected: Bool = false
    @Published public private(set) var isOnWifiUnmetered: Bool = true
    @Published public private(set) var isTun0Active: Bool = false
    @Published public private(set) var isFlushing: Bool = false
    @Published public private(set) var lastSyncNote: String = "Idle"

    private let pathMonitor = NWPathMonitor()
    private let monitorQueue = DispatchQueue(label: "com.sealambda.macrodoc.network.monitor")
    private var registeredIdentifiers: Set<String> = []

    public var pendingOutboxCount: Int {
        outboxJobs.filter { $0.state != .succeeded && $0.state != .cancelled }.count
    }

    public init(
        roots: VaultStorageRoots,
        environment: SideloadEnvironment = .detect(),
        keystore: IosKeystoreBridge
    ) {
        self.roots = roots
        self.environment = environment
        self.keystore = keystore
        startNetworkMonitor()
        loadSavedPackPairing()
        refreshLists()
    }

    /// Returns the first actually configured sync target, or `nil` for local-first vault saves.
    public func configuredSyncTarget() -> FfiSyncTargetRef? {
        let raw = keystore.loadSyncTargetsJson()
        guard let data = raw.data(using: .utf8),
            let entries = try? JSONDecoder().decode([SyncTargetEntry].self, from: data),
            let first = entries.first(where: \.isConfigured)
        else {
            return nil
        }
        let kind: FfiSyncTargetKind = first.kind == "git_inbox" ? .gitInbox : .paperlessNgx
        return FfiSyncTargetRef(targetId: first.targetId, targetKind: kind)
    }

    public var hasConfiguredSyncTarget: Bool {
        configuredSyncTarget() != nil
    }

    /// Registers launch handlers strictly for identifiers actually declared in `Info.plist`.
    public func registerPermittedBackgroundTasks() {
        guard !environment.isLiveContainerExperimental else {
            lastSyncNote =
                "LiveContainer detected: BGTaskScheduler disabled (foreground + beginBackgroundTask only)."
            return
        }
        for rawId in environment.permittedBGTaskIdentifiers {
            let clean = rawId.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !clean.isEmpty else { continue }
            let concreteId: String
            if clean.hasSuffix(".*") {
                guard clean.contains(".sync.continued.") else { continue }
                let prefix = clean.replacingOccurrences(of: ".*", with: "")
                concreteId = "\(prefix).batch"
            } else {
                concreteId = clean
            }
            guard !registeredIdentifiers.contains(concreteId) else { continue }
            let registered = BGTaskScheduler.shared.register(forTaskWithIdentifier: concreteId, using: .main)
            { [weak self] task in
                MainActor.assumeIsolated {
                    self?.handleBackgroundTask(task)
                }
            }
            if registered {
                registeredIdentifiers.insert(concreteId)
            }
        }
    }

    nonisolated private static func submitBackgroundTaskRequest(_ request: BGTaskRequest) {
        BGTaskScheduler.shared.submitTaskRequest(request) { _ in }
    }

    nonisolated private static func installExpirationHandler(
        on task: BGTask,
        expiredFlag: OSAllocatedUnfairLock<Bool>,
        scheduler: SyncScheduler
    ) {
        task.expirationHandler = { [weak scheduler] in
            expiredFlag.withLock { $0 = true }
            Task { @MainActor [weak scheduler] in
                scheduler?.lastSyncNote = "Background task expired cleanly."
            }
        }
    }

    /// Immediate `~30s` `beginBackgroundTask` flush via `macrodocControlFlushOutbox` (`rustls`)
    /// + best-effort `BGProcessingTask` / `BGContinuedProcessingTask`.
    public func kickImmediateBackgroundFlush() {
        guard !isFlushing else { return }
        isFlushing = true
        try? keystore.ensureOutboxOpen()
        refreshLists()

        var bgTaskId: UIBackgroundTaskIdentifier = .invalid
        bgTaskId = UIApplication.shared.beginBackgroundTask(withName: "com.sealambda.macrodoc.outbox.flush") {
            if bgTaskId != .invalid {
                UIApplication.shared.endBackgroundTask(bgTaskId)
                bgTaskId = .invalid
            }
        }

        let vaultPath = roots.vaultRoot.path
        let outboxPath = roots.outboxRoot.path
        let targetConfigsJson = keystore.loadSyncTargetsJson()
        let connected = isConnected
        let unmetered = isOnWifiUnmetered
        let tun = isTun0Active

        Task {
            let result: Result<FfiFlushSummary, Error> = await Task.detached(priority: .utility) {
                do {
                    let summary = try macrodocControlFlushOutbox(
                        vaultRoot: vaultPath,
                        outboxRoot: outboxPath,
                        targetConfigsJson: targetConfigsJson,
                        connected: connected,
                        unmeteredWifi: unmetered,
                        isTun0Vpn: tun
                    )
                    return .success(summary)
                } catch {
                    return .failure(error)
                }
            }.value

            await MainActor.run {
                self.isFlushing = false
                switch result {
                case .success(let summary):
                    let policy = macrodocControlEvaluateSyncNetworkPolicy(
                        payloadBytes: 2 * 1024 * 1024,
                        isTun0Vpn: tun
                    )
                    if summary.attemptedCount == 0 {
                        self.lastSyncNote =
                            policy.meteredCellularAllowed
                            ? "Outbox empty (rustls ready)."
                            : "Waiting for unmetered Wi-Fi (>5 MiB deferred)."
                    } else {
                        self.lastSyncNote =
                            "Flushed \(summary.succeededCount)/\(summary.attemptedCount) (\(summary.deferredCount) deferred, \(summary.failedCount) failed)."
                    }
                case .failure(let err):
                    self.lastSyncNote = "Outbox flush failed: \(err.localizedDescription)"
                }
                self.refreshLists()
                self.scheduleOvernightProcessingIfPermitted()
                if bgTaskId != .invalid {
                    UIApplication.shared.endBackgroundTask(bgTaskId)
                    bgTaskId = .invalid
                }
            }
        }
    }

    public func createApprovedPaperlessTag(tagName: String) async throws -> Int64 {
        let targetConfigsJson = keystore.loadSyncTargetsJson()
        return try await Task.detached(priority: .userInitiated) {
            try macrodocControlCreatePaperlessTagApproved(
                targetConfigJson: targetConfigsJson,
                tagName: tagName
            )
        }.value
    }

    public func scheduleOvernightProcessingIfPermitted() {
        guard !environment.isLiveContainerExperimental else { return }
        if let procId = environment.permittedBGTaskIdentifiers.first(where: { $0.hasSuffix(".sync.process") }
        ),
            registeredIdentifiers.contains(procId)
        {
            let req = BGProcessingTaskRequest(identifier: procId)
            req.requiresNetworkConnectivity = true
            req.requiresExternalPower = true
            Self.submitBackgroundTaskRequest(req)
        }
        if let wildcard = environment.permittedBGTaskIdentifiers.first(where: {
            $0.contains(".sync.continued.")
        }) {
            let prefix = wildcard.replacingOccurrences(of: ".*", with: "")
            let concreteId = "\(prefix).batch"
            if registeredIdentifiers.contains(concreteId) {
                let contReq = BGContinuedProcessingTaskRequest(
                    identifier: concreteId,
                    title: "Macrodoc Vault Sync",
                    subtitle: "Uploading encrypted outbox via rustls"
                )
                Self.submitBackgroundTaskRequest(contReq)
            }
        }
    }

    public func refreshLists() {
        try? keystore.ensureOutboxOpen()
        outboxJobs = (try? macrodocControlListOutboxJobs(outboxRoot: roots.outboxRoot.path)) ?? []
        modelPacks = (try? macrodocControlListModelPacks(modelsRoot: roots.modelsRoot.path)) ?? []
    }

    private func handleBackgroundTask(_ task: BGTask) {
        let expiredFlag = OSAllocatedUnfairLock(initialState: false)
        Self.installExpirationHandler(on: task, expiredFlag: expiredFlag, scheduler: self)
        try? keystore.ensureOutboxOpen()
        let vaultPath = roots.vaultRoot.path
        let outboxPath = roots.outboxRoot.path
        let targetConfigsJson = keystore.loadSyncTargetsJson()
        let connected = isConnected
        let unmetered = isOnWifiUnmetered
        let tun = isTun0Active

        Task {
            let ok = await Task.detached(priority: .utility) { () -> Bool in
                guard !expiredFlag.withLock({ $0 }) else { return false }
                do {
                    _ = try macrodocControlFlushOutbox(
                        vaultRoot: vaultPath,
                        outboxRoot: outboxPath,
                        targetConfigsJson: targetConfigsJson,
                        connected: connected,
                        unmeteredWifi: unmetered,
                        isTun0Vpn: tun
                    )
                    return true
                } catch {
                    return false
                }
            }.value

            await MainActor.run {
                self.refreshLists()
                task.setTaskCompleted(success: ok)
            }
        }
    }

    private func startNetworkMonitor() {
        pathMonitor.pathUpdateHandler = { [weak self] path in
            let connected = path.status == .satisfied
            let unmetered = !path.isExpensive && !path.isConstrained
            let tun = path.availableInterfaces.contains { iface in
                iface.type == .other || iface.name.hasPrefix("utun")
            }
            Task { @MainActor [weak self] in
                self?.isConnected = connected
                self?.isOnWifiUnmetered = unmetered
                self?.isTun0Active = tun
                if connected && (self?.pendingOutboxCount ?? 0) > 0 {
                    self?.kickImmediateBackgroundFlush()
                }
            }
        }
        pathMonitor.start(queue: monitorQueue)
    }
}

public struct SyncSettingsView: View {
    @ObservedObject var keystore: IosKeystoreBridge
    @ObservedObject var camera: CameraSessionController
    @ObservedObject var syncScheduler: SyncScheduler

    @State private var paperlessUrl: String = ""
    @State private var paperlessToken: String = ""
    @State private var newTagName: String = ""
    @State private var tagStatusNotice: String = ""

    public init(
        keystore: IosKeystoreBridge,
        camera: CameraSessionController,
        syncScheduler: SyncScheduler
    ) {
        self.keystore = keystore
        self.camera = camera
        self.syncScheduler = syncScheduler
    }

    public var body: some View {
        NavigationStack {
            List {
                if keystore.environment.isLiveContainerExperimental {
                    Section("Experimental Host Warning") {
                        Label(
                            "Running inside LiveContainer (Reduced Isolation). BGTaskScheduler disabled; SEP keys share host process.",
                            systemImage: "exclamationmark.shield.fill"
                        )
                        .foregroundStyle(.orange)
                        .font(.caption)
                    }
                } else if keystore.environment.isSideloadBuild {
                    Section("1-App-ID Sideload Mode") {
                        Label(
                            "Macrodoc-Sideload (zero .appex, zero App Groups, 7-day refresh window). Keep KEK_recovery exported.",
                            systemImage: "arrow.triangle.2.circlepath"
                        )
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    }
                }

                Section("Paperless-ngx Target (Keychain Stored)") {
                    TextField("https://paperless.home.arpa", text: $paperlessUrl)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .keyboardType(.URL)
                    SecureField("API Token", text: $paperlessToken)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    Button("Save Target Configuration") {
                        savePaperlessTarget()
                    }
                    HStack {
                        TextField("New Approved Tag Name", text: $newTagName)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                        Button("Create Tag") {
                            createApprovedTag()
                        }
                        .disabled(newTagName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    }
                    if !tagStatusNotice.isEmpty {
                        Text(tagStatusNotice)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }

                Section("In-Process Transport & BGTaskScheduler") {
                    LabeledContent("Transport", value: "reqwest + rustls (nsurlsessiond OFF)")
                    LabeledContent(
                        "Network",
                        value: syncScheduler.isOnWifiUnmetered ? "Unmetered Wi-Fi" : "Cellular / Constrained")
                    LabeledContent(
                        "Permitted BG IDs", value: "\(keystore.environment.permittedBGTaskIdentifiers.count)")
                    Text(syncScheduler.lastSyncNote)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    Button(syncScheduler.isFlushing ? "Flushing..." : "Flush Outbox Now") {
                        syncScheduler.kickImmediateBackgroundFlush()
                    }
                    .disabled(syncScheduler.isFlushing)
                }

                Section("Outbox Jobs (\(syncScheduler.outboxJobs.count))") {
                    if syncScheduler.outboxJobs.isEmpty {
                        Text("No pending outbox jobs.")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    } else {
                        ForEach(syncScheduler.outboxJobs, id: \.jobId) { job in
                            VStack(alignment: .leading, spacing: 2) {
                                Text(job.deterministicFilename)
                                    .font(.caption.monospaced())
                                Text(
                                    "\(String(describing: job.targetKind)) · \(String(describing: job.state)) (attempts: \(job.attemptCount))"
                                )
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                            }
                        }
                    }
                }

                ModelPacksSection(
                    keystore: keystore,
                    camera: camera,
                    syncScheduler: syncScheduler
                )
            }
            .navigationTitle("Sync & Models")
            .onAppear {
                loadSavedTargetFields()
                syncScheduler.refreshLists()
            }
        }
    }

    private func loadSavedTargetFields() {
        let raw = keystore.loadSyncTargetsJson()
        if let data = raw.data(using: .utf8),
            let entries = try? JSONDecoder().decode([SyncTargetEntry].self, from: data),
            let first = entries.first
        {
            paperlessUrl = first.baseUrl
            paperlessToken = first.authToken
        }
    }

    private func savePaperlessTarget() {
        let cleanUrl = paperlessUrl.trimmingCharacters(in: .whitespacesAndNewlines)
        let cleanToken = paperlessToken.trimmingCharacters(in: .whitespacesAndNewlines)
        do {
            if cleanUrl.isEmpty {
                try keystore.saveSyncTargetsJson("[]")
                tagStatusNotice = "Cleared sync target (local-first vault only)."
                return
            }
            let entry = SyncTargetEntry(
                targetId: "default-paperless",
                kind: "paperless_ngx",
                baseUrl: cleanUrl,
                authToken: cleanToken
            )
            let encoded = try JSONEncoder().encode([entry])
            if let str = String(data: encoded, encoding: .utf8) {
                try keystore.saveSyncTargetsJson(str)
                tagStatusNotice = "Saved Paperless-ngx target to Keychain."
            }
        } catch {
            tagStatusNotice = error.localizedDescription
        }
    }

    private func createApprovedTag() {
        let name = newTagName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty else { return }
        Task {
            do {
                let tagId = try await syncScheduler.createApprovedPaperlessTag(tagName: name)
                await MainActor.run {
                    tagStatusNotice = "Created approved Paperless tag '\(name)' (id: \(tagId))."
                    newTagName = ""
                }
            } catch {
                await MainActor.run {
                    tagStatusNotice = "Tag creation failed: \(error.localizedDescription)"
                }
            }
        }
    }
}
