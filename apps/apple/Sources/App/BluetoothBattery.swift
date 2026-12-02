import CoreBluetooth

/// Charge of Bluetooth pads that GameController can't read. An Xbox pad over Bluetooth reports
/// level 0 and an unknown state there, but it serves the standard GATT Battery Service
/// (0x180F, characteristic 0x2A19), which macOS and iPadOS let any app read from a pad they
/// already hold connected. Only a level comes through: no charging state.
@MainActor
final class BluetoothBattery: NSObject {
    /// Charge 0...1 by the peripheral's name, which GameController shares as `vendorName`.
    private(set) var levels: [String: Float] = [:]
    var onChange: (() -> Void)?

    private static let service = CBUUID(string: "180F")
    private static let level = CBUUID(string: "2A19")
    // Created on first use: making the manager is what asks for Bluetooth permission.
    private var central: CBCentralManager?
    /// The pads of the last poll. CoreBluetooth cancels a connect to a peripheral nobody holds.
    private var pads: [CBPeripheral] = []

    /// Reads every connected pad's charge again; call it on a slow timer.
    func poll() {
        guard let central else {
            central = CBCentralManager(delegate: self, queue: .main)
            return
        }
        guard central.state == .poweredOn else { return }
        pads = central.retrieveConnectedPeripherals(withServices: [Self.service])
        for p in pads {
            p.delegate = self
            if p.state == .connected {
                read(p)
            } else {
                central.connect(p)
            }
        }
    }

    private func read(_ p: CBPeripheral) {
        if let s = p.services?.first(where: { $0.uuid == Self.service }),
           let c = s.characteristics?.first(where: { $0.uuid == Self.level }) {
            p.readValue(for: c)
        } else {
            p.discoverServices([Self.service])
        }
    }
}

// Every callback arrives on the main queue (the manager is made with it), so main-actor methods are safe.
extension BluetoothBattery: @preconcurrency CBCentralManagerDelegate, @preconcurrency CBPeripheralDelegate {
    func centralManagerDidUpdateState(_ central: CBCentralManager) {
        poll()
    }

    func centralManager(_ central: CBCentralManager, didConnect peripheral: CBPeripheral) {
        read(peripheral)
    }

    func peripheral(_ p: CBPeripheral, didDiscoverServices error: Error?) {
        for s in p.services ?? [] { p.discoverCharacteristics([Self.level], for: s) }
    }

    func peripheral(_ p: CBPeripheral, didDiscoverCharacteristicsFor s: CBService, error: Error?) {
        for c in s.characteristics ?? [] { p.readValue(for: c) }
    }

    func peripheral(_ p: CBPeripheral, didUpdateValueFor c: CBCharacteristic, error: Error?) {
        guard let name = p.name, let byte = c.value?.first, byte <= 100 else { return }
        let level = Float(byte) / 100
        if levels[name] != level {
            levels[name] = level
            onChange?()
        }
    }
}
