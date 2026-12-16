// SPDX-License-Identifier: MPL-2.0
import CryptoKit
import Foundation

/// Pure-Swift RFC 9180 HPKE (`DHKEM(X25519, HKDF-SHA256)`, `HKDF-SHA256`, `ChaCha20Poly1305`)
/// streaming sealer producing the exact `MDOCHPK1` wire format opened by `macrodoc-vault`.
/// Keeps `MacrodocShareExt.appex` free of `libmacrodoc_ffi.a` linkage and well below 28 MiB RSS.
enum HpkeIngressSealer {
    private static let magic = Data("MDOCHPK1".utf8)
    private static let info = Data("macrodoc.v1.hpke.ingress".utf8)
    private static let chunkLen = 65_536

    enum SealError: Error {
        case invalidPublicKey
        case invalidEncappedKey
        case chunkIndexOverflow
        case chunkLengthOverflow
    }

    static func sealFile(
        sourceURL: URL,
        recipientPublicKey: Data,
        destinationURL: URL
    ) throws {
        guard recipientPublicKey.count == 32 else {
            throw SealError.invalidPublicKey
        }
        let recipientKey = try Curve25519.KeyAgreement.PublicKey(rawRepresentation: recipientPublicKey)
        var sender = try HPKE.Sender(
            recipientKey: recipientKey,
            ciphersuite: .Curve25519_SHA256_ChachaPoly,
            info: info
        )
        let enc = sender.encapsulatedKey
        guard enc.count == 32 else {
            throw SealError.invalidEncappedKey
        }

        let srcHandle = try FileHandle(forReadingFrom: sourceURL)
        defer { try? srcHandle.close() }

        let fm = FileManager.default
        if !fm.createFile(
            atPath: destinationURL.path,
            contents: nil,
            attributes: [.posixPermissions: 0o600]
        ) {
            throw CocoaError(.fileWriteUnknown)
        }
        let dstHandle = try FileHandle(forWritingTo: destinationURL)
        defer { try? dstHandle.close() }

        try dstHandle.write(contentsOf: magic)
        try dstHandle.write(contentsOf: enc)

        var chunkIdx: UInt32 = 0
        var reachedEof = false
        while !reachedEof {
            try autoreleasepool {
                guard let chunk = try srcHandle.read(upToCount: chunkLen), !chunk.isEmpty else {
                    reachedEof = true
                    return
                }
                let aad = makeAad(chunkIndex: chunkIdx, isFinal: false)
                let ct = try sender.seal(chunk, authenticating: aad)
                guard let ctLen = UInt32(exactly: ct.count) else {
                    throw SealError.chunkLengthOverflow
                }
                try dstHandle.write(contentsOf: bigEndianBytes(ctLen))
                try dstHandle.write(contentsOf: ct)
                let (next, overflow) = chunkIdx.addingReportingOverflow(1)
                if overflow {
                    throw SealError.chunkIndexOverflow
                }
                chunkIdx = next
            }
        }

        // Authenticated empty final chunk (`is_final = 1`) + 4-byte zero EOF sentinel.
        let finalAad = makeAad(chunkIndex: chunkIdx, isFinal: true)
        let finalCt = try sender.seal(Data(), authenticating: finalAad)
        guard let finalLen = UInt32(exactly: finalCt.count) else {
            throw SealError.chunkLengthOverflow
        }
        try dstHandle.write(contentsOf: bigEndianBytes(finalLen))
        try dstHandle.write(contentsOf: finalCt)
        try dstHandle.write(contentsOf: bigEndianBytes(0))
        try dstHandle.synchronize()
    }

    private static func makeAad(chunkIndex: UInt32, isFinal: Bool) -> Data {
        var aad = bigEndianBytes(chunkIndex)
        aad.append(isFinal ? 1 : 0)
        return aad
    }

    private static func bigEndianBytes(_ value: UInt32) -> Data {
        var be = value.bigEndian
        return withUnsafeBytes(of: &be) { Data($0) }
    }
}
