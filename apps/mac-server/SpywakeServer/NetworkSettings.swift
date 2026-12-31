import SwiftUI

struct NetworkSettings: View {
    let binary: URL
    @State var listen: String
    @State var origin: String
    let onSave: (String, String) -> Void
    let onCancel: () -> Void
    @State private var error: String?
    @State private var saving = false

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 10) {
                GridRow {
                    Text("Listen address")
                    TextField("Use server configuration", text: $listen)
                        .accessibilityLabel("Listen address")
                }
                GridRow {
                    Text("Web address")
                    TextField("Use listen address", text: $origin)
                        .accessibilityLabel("Web address")
                }
            }
            .disabled(saving)

            VStack(alignment: .leading, spacing: 4) {
                Text(error ?? "A wildcard listen address requires an HTTPS web address.")
                    .foregroundStyle(error == nil ? Color.secondary : Color.red)
                    .lineLimit(2, reservesSpace: true)
                Text("Restart the server to apply changes.")
                    .foregroundStyle(.secondary)
            }
            .font(.callout)

            HStack {
                Spacer()
                Button("Cancel", action: onCancel)
                    .keyboardShortcut(.cancelAction)
                Button("Save", action: save)
                    .keyboardShortcut(.defaultAction)
                    .disabled(saving)
            }
        }
        .padding(20)
        .frame(width: 460)
    }

    private func save() {
        saving = true
        Task {
            defer { saving = false }
            do {
                if let message = try await Self.validationMessage(binary: binary, listen: listen, origin: origin) {
                    error = message.replacingOccurrences(of: "ListenAddress", with: "Listen address")
                        .replacingOccurrences(of: "Origin", with: "Web address")
                } else {
                    onSave(listen, origin)
                }
            } catch {
                self.error = "Could not validate the server’s network settings."
            }
        }
    }

    static func validationMessage(binary: URL, listen: String, origin: String) async throws -> String? {
        let data = try await ServerCommand.run(binary, ["--validate-mac-network", listen, origin])
        let message = String(decoding: data, as: UTF8.self).trimmingCharacters(in: .newlines)
        return message.isEmpty ? nil : message
    }
}
