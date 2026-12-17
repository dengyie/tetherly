// SPDX-License-Identifier: Apache-2.0 OR MIT

import Foundation

public enum RemoteKeyModifier: UInt8, CaseIterable, Sendable {
    case shift = 1
    case ctrl = 2
    case alt = 4
    case win = 8

    public var winVK: UInt16 {
        switch self {
        case .shift: return RemoteKeyboardMapper.vkShift
        case .ctrl: return RemoteKeyboardMapper.vkControl
        case .alt: return RemoteKeyboardMapper.vkMenu
        case .win: return RemoteKeyboardMapper.vkLWin
        }
    }
}

public struct KeyEventStep: Equatable, Sendable {
    public let vk: UInt16
    public let down: Bool
    public let mods: UInt8

    public init(vk: UInt16, down: Bool, mods: UInt8) {
        self.vk = vk
        self.down = down
        self.mods = mods
    }
}

public enum TextCommitAction: Equatable, Sendable {
    case keyTap(vk: UInt16, extraMods: UInt8)
    case unicodeText(String)
}

public enum TextDispatchStep: Equatable, Sendable {
    case key(KeyEventStep)
    case unicodeText(String)
}

/// Pure-Swift keyboard mapping & sticky-modifier sequence planner shared across iOS UI and tests.
public enum RemoteKeyboardMapper {
    public static let modShift: UInt8 = 1
    public static let modCtrl: UInt8 = 2
    public static let modAlt: UInt8 = 4
    public static let modWin: UInt8 = 8

    public static let vkBack: UInt16 = 0x08
    public static let vkTab: UInt16 = 0x09
    public static let vkReturn: UInt16 = 0x0D
    public static let vkPause: UInt16 = 0x13
    public static let vkShift: UInt16 = 0x10
    public static let vkControl: UInt16 = 0x11
    public static let vkMenu: UInt16 = 0x12
    public static let vkCapital: UInt16 = 0x14
    public static let vkEscape: UInt16 = 0x1B
    public static let vkSpace: UInt16 = 0x20
    public static let vkPrior: UInt16 = 0x21
    public static let vkNext: UInt16 = 0x22
    public static let vkEnd: UInt16 = 0x23
    public static let vkHome: UInt16 = 0x24
    public static let vkLeft: UInt16 = 0x25
    public static let vkUp: UInt16 = 0x26
    public static let vkRight: UInt16 = 0x27
    public static let vkDown: UInt16 = 0x28
    public static let vkSnapshot: UInt16 = 0x2C
    public static let vkInsert: UInt16 = 0x2D
    public static let vkDelete: UInt16 = 0x2E
    public static let vkLWin: UInt16 = 0x5B
    public static let vkRWin: UInt16 = 0x5C
    public static let vkApps: UInt16 = 0x5D
    public static let vkF1: UInt16 = 0x70
    public static let vkF13: UInt16 = 0x7C
    public static let vkNumLock: UInt16 = 0x90
    public static let vkScroll: UInt16 = 0x91
    public static let vkOem102: UInt16 = 0xE2

    private static let pressOrder: [RemoteKeyModifier] = [.ctrl, .alt, .shift, .win]

    /// Translates printable / control ASCII characters into `(win32VkCode, needsShift)`.
    public static func asciiToWinVK(_ ch: Character) -> (vk: UInt16, needsShift: Bool)? {
        // Normalize Windows CRLF grapheme clusters before ASCII inspection.
        if ch == "\r\n" || ch == "\n" || ch == "\r" {
            return (vkReturn, false)
        }
        guard ch.unicodeScalars.count == 1, let scalar = ch.unicodeScalars.first, scalar.isASCII else {
            return nil
        }
        let code = UInt16(scalar.value)
        switch scalar.value {
        case 0x61...0x7A: // 'a'...'z'
            return (0x41 + (code - 0x61), false)
        case 0x41...0x5A: // 'A'...'Z'
            return (0x41 + (code - 0x41), true)
        case 0x30...0x39: // '0'...'9'
            return (0x30 + (code - 0x30), false)
        case 0x20: return (vkSpace, false)
        case 0x09: return (vkTab, false)
        case 0x0A, 0x0D: return (vkReturn, false)
        case 0x29: return (0x30, true) // ')'
        case 0x21: return (0x31, true) // '!'
        case 0x40: return (0x32, true) // '@'
        case 0x23: return (0x33, true) // '#'
        case 0x24: return (0x34, true) // '$'
        case 0x25: return (0x35, true) // '%'
        case 0x5E: return (0x36, true) // '^'
        case 0x26: return (0x37, true) // '&'
        case 0x2A: return (0x38, true) // '*'
        case 0x28: return (0x39, true) // '('
        case 0x3B: return (0xBA, false) // ';'
        case 0x3A: return (0xBA, true)  // ':'
        case 0x3D: return (0xBB, false) // '='
        case 0x2B: return (0xBB, true)  // '+'
        case 0x2C: return (0xBC, false) // ','
        case 0x3C: return (0xBC, true)  // '<'
        case 0x2D: return (0xBD, false) // '-'
        case 0x5F: return (0xBD, true)  // '_'
        case 0x2E: return (0xBE, false) // '.'
        case 0x3E: return (0xBE, true)  // '>'
        case 0x2F: return (0xBF, false) // '/'
        case 0x3F: return (0xBF, true)  // '?'
        case 0x60: return (0xC0, false) // '`'
        case 0x7E: return (0xC0, true)  // '~'
        case 0x5B: return (0xDB, false) // '['
        case 0x7B: return (0xDB, true)  // '{'
        case 0x5C: return (0xDC, false) // '\'
        case 0x7C: return (0xDC, true)  // '|'
        case 0x5D: return (0xDD, false) // ']'
        case 0x7D: return (0xDD, true)  // '}'
        case 0x27: return (0xDE, false) // '''
        case 0x22: return (0xDE, true)  // '"'
        default:
            return nil
        }
    }

    /// Maps a USB HID Keyboard/Keypad page usage code (matching `UIKeyboardHIDUsage.rawValue`) to Win32 VK.
    public static func winVK(forHIDUsage raw: UInt32) -> UInt16? {
        // HID A..Z (0x04..0x1D) -> VK 'A'..'Z' (0x41..0x5A)
        if raw >= 0x04 && raw <= 0x1D {
            return UInt16(0x41 + (raw - 0x04))
        }
        // HID 1..9 (0x1E..0x26) -> VK '1'..'9' (0x31..0x39)
        if raw >= 0x1E && raw <= 0x26 {
            return UInt16(0x31 + (raw - 0x1E))
        }
        // HID F1..F12 (0x3A..0x45) -> VK_F1..VK_F12 (0x70..0x7B)
        if raw >= 0x3A && raw <= 0x45 {
            return UInt16(0x70 + (raw - 0x3A))
        }
        // HID F13..F24 (0x68..0x73) -> VK_F13..VK_F24 (0x7C..0x87)
        if raw >= 0x68 && raw <= 0x73 {
            return UInt16(vkF13 + UInt16(raw - 0x68))
        }
        // Keypad 1..9 (0x59..0x61) -> VK_NUMPAD1..VK_NUMPAD9 (0x61..0x69)
        if raw >= 0x59 && raw <= 0x61 {
            return UInt16(0x61 + (raw - 0x59))
        }

        switch raw {
        case 0x27: return 0x30          // keyboard0
        case 0x28, 0x58: return vkReturn // keyboardReturnOrEnter, keypadEnter
        case 0x29: return vkEscape      // keyboardEscape
        case 0x2A: return vkBack        // keyboardDeleteOrBackspace
        case 0x2B: return vkTab         // keyboardTab
        case 0x2C: return vkSpace       // keyboardSpacebar
        case 0x2D: return 0xBD          // keyboardHyphen
        case 0x2E, 0x67: return 0xBB    // keyboardEqualSign, keypadEqualSign
        case 0x2F: return 0xDB          // keyboardOpenBracket
        case 0x30: return 0xDD          // keyboardCloseBracket
        case 0x31, 0x32: return 0xDC    // keyboardBackslash, keyboardNonUSPound (ISO #/~)
        case 0x33: return 0xBA          // keyboardSemicolon
        case 0x34: return 0xDE          // keyboardQuote
        case 0x35: return 0xC0          // keyboardGraveAccentAndTilde
        case 0x36: return 0xBC          // keyboardComma
        case 0x37: return 0xBE          // keyboardPeriod
        case 0x38: return 0xBF          // keyboardSlash
        case 0x39: return vkCapital     // keyboardCapsLock
        case 0x46: return vkSnapshot    // keyboardPrintScreen
        case 0x47: return vkScroll      // keyboardScrollLock
        case 0x48: return vkPause       // keyboardPause
        case 0x49: return vkInsert      // keyboardInsert
        case 0x4A: return vkHome        // keyboardHome
        case 0x4B: return vkPrior       // keyboardPageUp
        case 0x4C: return vkDelete      // keyboardDeleteForward
        case 0x4D: return vkEnd         // keyboardEnd
        case 0x4E: return vkNext        // keyboardPageDown
        case 0x4F: return vkRight       // keyboardRightArrow
        case 0x50: return vkLeft        // keyboardLeftArrow
        case 0x51: return vkDown        // keyboardDownArrow
        case 0x52: return vkUp          // keyboardUpArrow
        case 0x53: return vkNumLock     // keypadNumLock
        case 0x54: return 0x6F          // keypadSlash
        case 0x55: return 0x6A          // keypadAsterisk
        case 0x56: return 0x6D          // keypadHyphen
        case 0x57: return 0x6B          // keypadPlus
        case 0x62: return 0x60          // keypad0
        case 0x63: return 0x6E          // keypadPeriod
        case 0x64: return vkOem102      // keyboardNonUSBackslash (ISO \|, VK_OEM_102)
        case 0x65: return vkApps        // keyboardApplication
        case 0xE0, 0xE4: return vkControl // left/right control
        case 0xE1, 0xE5: return vkShift   // left/right shift
        case 0xE2, 0xE6: return vkMenu    // left/right alt
        case 0xE3: return vkLWin        // keyboardLeftGUI
        case 0xE7: return vkRWin        // keyboardRightGUI
        default: return nil
        }
    }

    public static func modBit(forVK vk: UInt16) -> UInt8 {
        switch vk {
        case vkShift: return modShift
        case vkControl: return modCtrl
        case vkMenu: return modAlt
        case vkLWin, vkRWin: return modWin
        default: return 0
        }
    }

    public static func isModifierVK(_ vk: UInt16) -> Bool {
        modBit(forVK: vk) != 0
    }

    public static func modifierPressSequence(mask: UInt8, initialMods: UInt8 = 0) -> [KeyEventStep] {
        var steps: [KeyEventStep] = []
        var running = initialMods
        for mod in pressOrder where (mask & mod.rawValue) != 0 {
            running |= mod.rawValue
            steps.append(KeyEventStep(vk: mod.winVK, down: true, mods: running))
        }
        return steps
    }

    public static func modifierReleaseSequence(mask: UInt8, activeMods: UInt8? = nil) -> [KeyEventStep] {
        var steps: [KeyEventStep] = []
        var running = activeMods ?? mask
        for mod in pressOrder.reversed() where (mask & mod.rawValue) != 0 {
            running &= ~mod.rawValue
            steps.append(KeyEventStep(vk: mod.winVK, down: false, mods: running))
        }
        return steps
    }

    /// Releases all non-modifier keys before modifiers in reverse canonical order
    /// so held chords never leak unmodified keys or leave modifiers stuck.
    public static func releaseHeldKeysSequence<S: Sequence>(heldVKs: S) -> [KeyEventStep] where S.Element == UInt16 {
        var nonModifiers: [UInt16] = []
        var modifierSet = Set<UInt16>()
        var activeMask: UInt8 = 0
        for vk in heldVKs {
            let bit = modBit(forVK: vk)
            if bit != 0 {
                modifierSet.insert(vk)
                activeMask |= bit
            } else if !nonModifiers.contains(vk) {
                nonModifiers.append(vk)
            }
        }
        nonModifiers.sort()

        var steps: [KeyEventStep] = []
        steps.reserveCapacity(nonModifiers.count + modifierSet.count)
        for vk in nonModifiers {
            steps.append(KeyEventStep(vk: vk, down: false, mods: activeMask))
        }

        var remainingModifiers = modifierSet
        for mod in pressOrder.reversed() {
            let candidates: [UInt16] = (mod == .win) ? [vkRWin, vkLWin] : [mod.winVK]
            for vk in candidates where remainingModifiers.contains(vk) {
                remainingModifiers.remove(vk)
                let stillHasBit = remainingModifiers.contains { modBit(forVK: $0) == mod.rawValue }
                if !stillHasBit {
                    activeMask &= ~mod.rawValue
                }
                steps.append(KeyEventStep(vk: vk, down: false, mods: activeMask))
            }
        }
        return steps
    }

    /// Builds a complete key-tap sequence pressing any needed modifiers, tapping `vk`, and releasing all modifiers in reverse order.
    public static func keyTapSequence(
        vk: UInt16,
        stickyMods: UInt8,
        extraMods: UInt8 = 0,
        modifiersAlreadyHeld: Bool = false
    ) -> [KeyEventStep] {
        let combined = stickyMods | extraMods
        let toPress = modifiersAlreadyHeld ? (extraMods & ~stickyMods) : combined
        var steps = modifierPressSequence(
            mask: toPress,
            initialMods: modifiersAlreadyHeld ? stickyMods : 0
        )
        steps.append(KeyEventStep(vk: vk, down: true, mods: combined))
        steps.append(KeyEventStep(vk: vk, down: false, mods: combined))
        steps.append(contentsOf: modifierReleaseSequence(mask: combined, activeMods: combined))
        return steps
    }

    /// Builds a macro key sequence (e.g. `[vkControl, vkMenu, vkDelete]`), combining with any sticky modifiers and releasing in reverse order.
    public static func macroSequence(
        vks: [UInt16],
        stickyMods: UInt8 = 0,
        modifiersAlreadyHeld: Bool = false
    ) -> [KeyEventStep] {
        guard let last = vks.last else { return [] }
        let prefix = Array(vks.dropLast())
        var prefixModMask: UInt8 = 0
        for vk in prefix {
            prefixModMask |= modBit(forVK: vk)
        }

        var steps: [KeyEventStep] = []
        var running: UInt8 = modifiersAlreadyHeld ? stickyMods : 0
        var pressedOrder: [UInt16] = []

        if !modifiersAlreadyHeld {
            let stickyOnly = stickyMods & ~prefixModMask
            for mod in pressOrder where (stickyOnly & mod.rawValue) != 0 {
                running |= mod.rawValue
                steps.append(KeyEventStep(vk: mod.winVK, down: true, mods: running))
                pressedOrder.append(mod.winVK)
            }
        }

        for modVK in prefix {
            let bit = modBit(forVK: modVK)
            if modifiersAlreadyHeld && bit != 0 && (running & bit) != 0 {
                continue
            }
            running |= bit
            steps.append(KeyEventStep(vk: modVK, down: true, mods: running))
            pressedOrder.append(modVK)
        }

        steps.append(KeyEventStep(vk: last, down: true, mods: running))
        steps.append(KeyEventStep(vk: last, down: false, mods: running))

        if modifiersAlreadyHeld {
            // Release newly pressed non-sticky prefix keys in reverse order first, then release held sticky modifiers.
            let nonStickyPrefix = pressedOrder.filter { vk in
                let bit = modBit(forVK: vk)
                return bit == 0 || (stickyMods & bit) == 0
            }
            for modVK in nonStickyPrefix.reversed() {
                let bit = modBit(forVK: modVK)
                running &= ~bit
                steps.append(KeyEventStep(vk: modVK, down: false, mods: running))
            }
            if running != 0 {
                steps.append(contentsOf: modifierReleaseSequence(mask: running, activeMods: running))
            }
        } else {
            for modVK in pressedOrder.reversed() {
                let bit = modBit(forVK: modVK)
                running &= ~bit
                steps.append(KeyEventStep(vk: modVK, down: false, mods: running))
            }
        }
        return steps
    }

    /// Plans how an IME submission should be dispatched given current sticky modifiers.
    /// Single ASCII + Ctrl/Alt/Win sticky modifiers emit a real Win32 VK combo; otherwise text is split across newlines.
    public static func commitTextPlan(text: String, stickyMods: UInt8) -> [TextCommitAction] {
        guard !text.isEmpty else { return [] }
        let normalized = text
            .replacingOccurrences(of: "\r\n", with: "\n")
            .replacingOccurrences(of: "\r", with: "\n")

        let actionMods = stickyMods & (modCtrl | modAlt | modWin)
        if actionMods != 0 && normalized.count == 1,
           let ch = normalized.first,
           let mapped = asciiToWinVK(ch) {
            let extra = mapped.needsShift ? modShift : 0
            return [.keyTap(vk: mapped.vk, extraMods: extra)]
        }

        var actions: [TextCommitAction] = []
        let lines = normalized.split(separator: "\n", omittingEmptySubsequences: false)
        for (idx, part) in lines.enumerated() {
            if !part.isEmpty {
                actions.append(.unicodeText(String(part)))
            }
            if idx < lines.count - 1 {
                actions.append(.keyTap(vk: vkReturn, extraMods: 0))
            }
        }
        return actions
    }

    /// Expands `commitTextPlan` into concrete dispatch steps that release any held sticky
    /// modifiers BEFORE dispatching `.unicodeText` chunks while preserving sticky modifiers
    /// for `.keyTap` shortcut combos (e.g. sticky `Ctrl` + `"c"`).
    public static func commitTextDispatchSequence(
        text: String,
        stickyMods: UInt8,
        modifiersAlreadyHeld: Bool = true
    ) -> [TextDispatchStep] {
        let actions = commitTextPlan(text: text, stickyMods: stickyMods)
        guard !actions.isEmpty else { return [] }

        if actions.count == 1, case .keyTap(let vk, let extraMods) = actions[0] {
            return keyTapSequence(
                vk: vk,
                stickyMods: stickyMods,
                extraMods: extraMods,
                modifiersAlreadyHeld: modifiersAlreadyHeld
            ).map { .key($0) }
        }

        var steps: [TextDispatchStep] = []
        if modifiersAlreadyHeld && stickyMods != 0 {
            steps.append(contentsOf: modifierReleaseSequence(mask: stickyMods).map { .key($0) })
        }
        for action in actions {
            switch action {
            case .unicodeText(let chunk):
                steps.append(.unicodeText(chunk))
            case .keyTap(let vk, let extraMods):
                steps.append(contentsOf: keyTapSequence(
                    vk: vk,
                    stickyMods: 0,
                    extraMods: extraMods,
                    modifiersAlreadyHeld: false
                ).map { .key($0) })
            }
        }
        return steps
    }
}
