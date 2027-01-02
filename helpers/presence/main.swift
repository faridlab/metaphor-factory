import CryptoKit
import Darwin
import Foundation
import LocalAuthentication
import Security

typealias Key = SecureEnclave.P256.Signing.PrivateKey

func failure(_ code: Int) -> NSError {
    NSError(domain: "FactoryPresence", code: code)
}

func refuse(_ error: Error, _ status: Int32) -> Never {
    let detail = error as NSError
    let domain = detail.domain.prefix(80).filter { $0.isLetter || $0.isNumber || ".-_".contains($0) }
    FileHandle.standardError.write(Data("\(domain) \(detail.code)\n".utf8))
    exit(status)
}

func report(_ fields: [String: Any]) throws {
    var result = fields
    result["format"] = 1
    let data = try JSONSerialization.data(withJSONObject: result)
    FileHandle.standardOutput.write(data)
}

func hex(_ data: Data) -> String {
    data.map { String(format: "%02x", $0) }.joined()
}

func enrol(_ path: String) throws {
    var error: Unmanaged<CFError>?
    guard let access = SecAccessControlCreateWithFlags(
        nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
        [.privateKeyUsage, .biometryCurrentSet], &error
    ) else {
        if let error { throw error.takeRetainedValue() }
        throw failure(3)
    }
    let key = try Key(accessControl: access)
    let fd = open(path, O_WRONLY | O_CREAT | O_EXCL, mode_t(0o600))
    guard fd >= 0 else { throw NSError(domain: NSPOSIXErrorDomain, code: Int(errno)) }
    let file = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
    try file.write(contentsOf: key.dataRepresentation)
    try file.synchronize()
    try file.close()
    try report(["public_key": hex(key.publicKey.x963Representation),
                "protection": "biometry-current-set"])
}

func sign(_ path: String, _ reason: String, _ context: LAContext) throws {
    let limit = 64 * 1024
    var message = Data()
    while let chunk = try FileHandle.standardInput.read(upToCount: limit + 1 - message.count),
          !chunk.isEmpty {
        message.append(chunk)
        guard message.count <= limit else { throw failure(4) }
    }
    let blob = try Data(contentsOf: URL(fileURLWithPath: path))
    context.localizedReason = reason
    let key = try Key(dataRepresentation: blob, authenticationContext: context)
    let signature: P256.Signing.ECDSASignature
    do {
        signature = try key.signature(for: message)
    } catch {
        refuse(error, 1)
    }
    try report(["public_key": hex(key.publicKey.x963Representation),
                "signature": hex(signature.rawRepresentation)])
}

func run() throws {
    let args = Array(CommandLine.arguments.dropFirst())
    let context = LAContext()
    var error: NSError?
    let available = SecureEnclave.isAvailable
    let biometry = context.canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, error: &error)
        && context.biometryType == .touchID
    if args == ["status"] {
        try report(["secure_enclave": available, "biometry": biometry])
        return
    }
    guard available else { throw failure(1) }
    guard biometry else { throw error ?? failure(2) }
    guard args.count >= 3, args[1] == "--key-file", !args[2].isEmpty else { throw failure(5) }
    if args.count == 3, args[0] == "enrol" {
        try enrol(args[2])
    } else if args.count == 5, args[0] == "sign", args[3] == "--reason", !args[4].isEmpty {
        try sign(args[2], args[4], context)
    } else {
        throw failure(5)
    }
}

do {
    try run()
} catch {
    refuse(error, 2)
}
