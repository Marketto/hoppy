// "Invia testo" screen, shared by the app and the Share extension (extension-safe): a file
// name (placeholder = the default "nota-AAAA-MM-GG-HHMM.txt"), the text with a size counter
// (max 1 MiB UTF-8) and «Avanti», which writes the file into the outbox and hands it to the
// normal device picker / send.
import SwiftUI

struct TextNoteView: View {
    let palette: Palette
    let onNext: (URL) -> Void
    let onCancel: () -> Void

    @State private var name = ""
    @State private var text: String
    @State private var failed = false
    private let defaultName: String

    init(text: String = "", palette: Palette, onNext: @escaping (URL) -> Void, onCancel: @escaping () -> Void) {
        _text = State(initialValue: text)
        self.palette = palette
        self.onNext = onNext
        self.onCancel = onCancel
        defaultName = TextNote.defaultName(prefix: L("text_name_prefix"))
    }

    private var bytes: Int { TextNote.byteCount(text) }
    private var tooLong: Bool { bytes > TextNote.maxBytes }

    var body: some View {
        NavigationView {
            Form {
                Section {
                    TextField(defaultName, text: $name)
                        .disableAutocorrection(true)
                        .textInputAutocapitalization(.never)
                        .accessibilityLabel(L("text_name_label"))
                        .accessibilityHint(L("text_name_hint", defaultName))
                } header: {
                    Text(L("text_name_label"))
                } footer: {
                    Text(L("text_name_hint", defaultName))
                }
                Section {
                    TextEditor(text: $text)
                        .frame(minHeight: 220)
                        .foregroundColor(palette.text)
                        .accessibilityLabel(L("text_content_label"))
                } header: {
                    Text(L("text_content_label"))
                } footer: {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(L("text_counter", Format.size(UInt64(bytes)), Format.size(UInt64(TextNote.maxBytes))))
                            .foregroundColor(tooLong ? palette.accent : palette.muted)
                        if tooLong {
                            Text(L("text_too_long")).foregroundColor(palette.accent)
                        }
                        if failed {
                            Text(L("text_save_failed")).foregroundColor(palette.accent)
                        }
                    }
                    .accessibilityElement(children: .combine)
                    .accessibilityAddTraits(.updatesFrequently)
                }
            }
            .navigationTitle(L("send_text"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button(L("cancel"), action: onCancel) }
                ToolbarItem(placement: .confirmationAction) {
                    Button(L("next"), action: next)
                        .disabled(!TextNote.isSendable(text))
                        .accessibilityHint(L("text_next_hint"))
                }
            }
        }
        .navigationViewStyle(.stack)
        .tint(palette.accent)
    }

    private func next() {
        guard TextNote.isSendable(text) else { return }
        do {
            onNext(try Outbox.stageText(text, name: name))
        } catch {
            failed = true
        }
    }
}
