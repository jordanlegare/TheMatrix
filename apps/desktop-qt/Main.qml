import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import QtQuick.Dialogs

ApplicationWindow {
    id: win
    width: 1440; height: 900; minimumWidth: 960; minimumHeight: 660
    visible: true; title: "TheMatrix · Desktop"
    property color bg: "#10151e"
    property color surface: "#19212d"
    property color panel: "#243141"
    property color accent: "#73e4ca"
    property color muted: "#acb9cb"
    property color ink: "#edf5fa"
    property int tab: 0
    property bool showMembers: false
    property int transferTab: 0
    property string submittedDraft: ""
    property bool statusExpanded: false
    property bool compact: width < 1200
    property bool modalOpen: confirmation.visible || roomSetup.visible || inviteDialog.visible || shareFile.visible || importRoster.visible || saveRoster.visible || saveFile.visible || saveDiagnostics.visible
    property var s: backend.state
    property bool ready: !backend.busy && !s.shutdown_unconfirmed
    property bool exitAfterDisconnect: false
    onClosing: function(close) {
        if (s.opened || backend.busy) {
            close.accepted = false
            if (ready && s.opened) {
                exitAfterDisconnect = true
                if (!command("disconnect")) exitAfterDisconnect = false
            }
        }
    }
    property string fileRoom: ""
    property string exportId: ""
    property string confirmOp: ""
    property var confirmArgs: ({})
    property string confirmText: ""
    color: bg
    font.family: "Sans Serif"
    font.pixelSize: 13
    palette.window: bg; palette.windowText: ink; palette.base: surface
    palette.text: ink; palette.button: panel; palette.buttonText: ink
    palette.highlight: accent; palette.highlightedText: bg
    function command(op,args) { return backend.command(op,args || {}) }
    function sendDraft() {
        if (!ready || !s.online || !composer.text.trim().length) return
        let body=composer.text
        if(command("send",{text:body})) submittedDraft=body
    }
    function shareCurrentRoom() { if(ready && s.online) {fileRoom=s.room_id;shareFile.open()} }
    function labelPhase(p) { return p ? String(p).replace(/([a-z])([A-Z])/g,"$1 $2") : "Seed" }
    function canCancel(p) { return ["Queued","Discovering","Downloading","Receiving","Verifying"].indexOf(String(p))>=0 }
    function navigate(page) { tab=page }
    function confirm(op,args,message) {
        confirmOp=op; confirmArgs=args; confirmText=message; confirmation.open()
    }
    function amount(n) {
        let v=Number(n||0), units=["B","KiB","MiB","GiB","TiB"], i=0
        while(v>=1024 && i<units.length-1){v/=1024;++i}
        return v.toFixed(i===0?0:1)+" "+units[i]
    }
    component Heading: Label { font.pixelSize: 24; font.weight: Font.DemiBold; color: win.ink; elide: Text.ElideRight; Layout.fillWidth: true }
    component SectionTitle: Label { font.pixelSize: 16; font.weight: Font.DemiBold; color: win.ink; elide: Text.ElideRight; Layout.fillWidth: true }
    component Field: TextField { Layout.fillWidth: true; implicitHeight: 38; selectByMouse: true; leftPadding: 12; rightPadding: 12; background: Rectangle { radius: 8; color: win.bg; border.color: parent.activeFocus ? win.accent : "#394859" } }
    component Rule: Rectangle { Layout.fillWidth: true; implicitHeight: 1; color: "#324052" }
    component EmptyHint: Item {
        property string heading: ""
        property string explanation: ""
        Layout.fillWidth: true; Layout.fillHeight: true; implicitHeight: 100
        Column { anchors.centerIn: parent; width: Math.max(0,parent.width-24); spacing: 8
            Label { width: parent.width; text: heading; font.pixelSize: 17; font.weight: Font.DemiBold; horizontalAlignment: Text.AlignHCenter; wrapMode: Text.Wrap; color: win.ink }
            Label { width: parent.width; text: explanation; color: win.muted; horizontalAlignment: Text.AlignHCenter; wrapMode: Text.Wrap }
        }
    }
    component Sub: Label { color: win.muted; font.pixelSize: 12; wrapMode: Text.Wrap }
    component Card: Rectangle {
        gradient: Gradient {
            GradientStop { position: 0; color: "#1b2939" }
            GradientStop { position: 1; color: win.surface }
        }
        radius: 12; border.color: "#304052"; Layout.fillWidth: true; clip: true
    }
    component Action: Button {
        id: actionButton
        enabled: win.ready; padding: 8; leftPadding: 12; rightPadding: 12
        implicitHeight: 38
        property bool primary: false
        property bool danger: false
        property string help: ""
        ToolTip.visible: hovered && help.length > 0
        ToolTip.delay: 450
        ToolTip.text: help
        Accessible.name: text
        background: Rectangle {
            radius: 7
            color: !actionButton.enabled ? "#1a2430" : actionButton.down ? "#285c53" : actionButton.primary ? win.accent : actionButton.danger ? "#442b36" : actionButton.hovered ? "#35475b" : "#293748"
            border.color: actionButton.activeFocus ? win.accent : "#3a4d60"
            Behavior on color { ColorAnimation { duration: 120 } }
        }
        contentItem: Label {
            text: actionButton.text; textFormat: Text.PlainText
            color: !actionButton.enabled ? "#74869a" : actionButton.primary && !actionButton.down ? win.bg : win.ink
            horizontalAlignment: Text.AlignHCenter; verticalAlignment: Text.AlignVCenter; elide: Text.ElideRight
            font.weight: Font.DemiBold
        }
    }
    component CopyText: TextEdit {
        readOnly: true; selectByMouse: true; color: win.ink; textFormat: TextEdit.PlainText
        wrapMode: TextEdit.Wrap; selectionColor: win.accent; selectedTextColor: win.bg; font.pixelSize: 13
    }
    Timer { interval: 2500; repeat: true; running: !!win.s.opened; onTriggered: if(win.ready && !win.modalOpen) win.command("poll",{tab:win.tab}) }
    Shortcut { sequence: "Ctrl+1"; enabled: !win.modalOpen; onActivated: win.navigate(0) }
    Shortcut { sequence: "Ctrl+2"; enabled: !win.modalOpen; onActivated: win.navigate(1) }
    Shortcut { sequence: "Ctrl+3"; enabled: !win.modalOpen; onActivated: win.navigate(2) }
    Shortcut { sequence: "Ctrl+4"; enabled: !win.modalOpen; onActivated: win.navigate(3) }
    Connections {
        target: backend
        function onCompleted(op,ok) {
            if(op==="send") { if(ok && composer.text===win.submittedDraft) composer.clear(); win.submittedDraft="" }
            if(op==="disconnect" && win.exitAfterDisconnect) {
                win.exitAfterDisconnect=false
                if(ok) Qt.callLater(function(){win.close()})
            }
            if(op==="disconnect" || op==="quitRoom" || op==="goOffline") {
                composer.clear(); win.fileRoom=""; win.exportId=""; providers.chosenProvider=""; providers.currentIndex=-1
            }
            if(op==="login" || op==="restore") password.clear()
            if(ok && (op==="login" || op==="restore" || op==="join" || op==="create" || op==="restoreRoom")) win.tab=0
            if(ok && (op==="join" || op==="create" || op==="restoreRoom")) roomSetup.close()
            if(ok && (op==="invite" || op==="authorize")) inviteDialog.close()
            if(ok && op==="localInspect") win.transferTab=1
        }
    }
    Dialog {
        id: confirmation; title: "Confirm action"; modal: true; anchors.centerIn: parent
        standardButtons: Dialog.Ok | Dialog.Cancel
        contentItem: Label { text: win.confirmText; wrapMode: Text.Wrap; textFormat: Text.PlainText; width: 420 }
        onAccepted: win.command(win.confirmOp,win.confirmArgs)
    }
    FileDialog {
        id: shareFile; title: "Share a regular local file"
        onAccepted: win.confirm("share",{url:selectedFile,room:win.fileRoom},"Publish encrypted offer to this room?\n"+selectedFile)
    }
    FileDialog {
        id: importRoster; title: "Import reviewed participant list"
        onAccepted: win.confirm("importRoster",{url:selectedFile,room:win.fileRoom},"Invite participants in this roster? Review the file before confirming.")
    }
    FileDialog {
        id: saveRoster; fileMode: FileDialog.SaveFile; title: "Export private participant roster"
        onAccepted: win.command("exportRoster",{url:selectedFile,room:win.fileRoom})
    }
    FileDialog {
        id: saveFile; fileMode: FileDialog.SaveFile; title: "Save verified copy"
        onAccepted: win.command("export",{url:selectedFile,id:win.exportId})
    }
    FileDialog {
        id: saveDiagnostics; fileMode: FileDialog.SaveFile; title: "Export redacted diagnostics"
        onAccepted: win.command("diagnostics",{url:selectedFile})
    }
    Dialog {
        id: roomSetup; objectName: "roomSetupDialog"
        title: "Open an encrypted room"; modal: true; anchors.centerIn: parent
        width: Math.min(490, win.width-48)
        standardButtons: Dialog.Close
        contentItem: ColumnLayout {
            spacing: 12
            Sub { Layout.fillWidth: true; text: "Join an existing room, create a private room, or restore a room using its saved hint." }
            SectionTitle { text: "Join a room" }
            Field { id: roomInput; placeholderText: "!room:server or #alias:server" }
            Action { text: "Join room"; primary: true; Layout.fillWidth: true; enabled: win.ready && !!win.s.authenticated && !win.s.running && roomInput.text.trim().length>0; onClicked: win.confirm("join",{text:roomInput.text.trim()},"Join this room?") }
            Rule {}
            Action { text: "Create a private encrypted room"; Layout.fillWidth: true; enabled: win.ready && !!win.s.authenticated && !win.s.running; onClicked: win.confirm("create",{},"Create a new encrypted room?") }
            Rule {}
            SectionTitle { text: "Advanced: restore room" }
            Field { id: hint; placeholderText: "64-character saved room hint" }
            Action { text: "Restore room"; Layout.fillWidth: true; enabled: win.ready && !!win.s.authenticated && !win.s.running && hint.text.length===64; onClicked: win.command("restoreRoom",{text:hint.text}) }
        }
    }
    Dialog {
        id: inviteDialog; objectName: "peopleDialog"
        title: "Manage a participant"; modal: true; anchors.centerIn: parent
        width: Math.min(450,win.width-48)
        standardButtons: Dialog.Close
        contentItem: ColumnLayout {
            spacing: 12
            Sub { Layout.fillWidth: true; text: "Invite a Matrix account to the room or authorize a sender on this device. These are separate actions." }
            Field { id: userId; placeholderText: "@user:server" }
            Action { text: "Invite to room"; primary: true; Layout.fillWidth: true; enabled: win.ready && !!win.s.online && userId.text.trim().length>0; onClicked: win.confirm("invite",{text:userId.text.trim()},"Invite this account to the current room?") }
            Action { text: "Authorize sender locally"; Layout.fillWidth: true; enabled: win.ready && !!win.s.online && userId.text.trim().length>0; onClicked: win.confirm("authorize",{text:userId.text.trim()},"Authorize this sender locally?") }
        }
    }
    ColumnLayout {
        anchors.fill: parent; anchors.margins: 14; spacing: 10
        Rectangle {
            Layout.fillWidth: true; implicitHeight: 58; radius: 12; color: win.surface; border.color: "#304052"
            RowLayout {
                anchors.fill: parent; anchors.margins: 10; spacing: 8
                Rectangle {
                    implicitWidth: 34; implicitHeight: 34; radius: 9; color: "#214b44"
                    Label { anchors.centerIn: parent; text: "M"; font.pixelSize: 20; font.bold: true; color: win.accent }
                }
                Label { text: "TheMatrix"; font.pixelSize: 19; font.weight: Font.DemiBold; color: win.ink }
                Item { implicitWidth: win.compact ? 4 : 18 }
                Repeater {
                    model: ["Conversation","Live swarm","Transfers","Settings"]
                    delegate: Button {
                        id: nav
                        required property string modelData
                        required property int index
                        objectName: "nav"+index
                        text: modelData; checkable: true; checked: win.tab===index
                        implicitWidth: Math.max(92, navLabel.implicitWidth+24); implicitHeight: 36
                        onClicked: win.navigate(index)
                        ToolTip.visible: hovered; ToolTip.delay: 500; ToolTip.text: modelData+" · Ctrl+"+(index+1)
                        Accessible.name: modelData
                        background: Rectangle {
                            radius: 8; color: nav.checked ? "#245248" : nav.hovered ? win.panel : "transparent"
                            border.color: nav.activeFocus ? win.accent : "transparent"
                        }
                        contentItem: Label { id: navLabel; text: nav.text; color: nav.checked ? win.accent : win.ink; horizontalAlignment: Text.AlignHCenter; verticalAlignment: Text.AlignVCenter; font.weight: nav.checked ? Font.DemiBold : Font.Normal }
                    }
                }
                Item { Layout.fillWidth: true }
                BusyIndicator { running: backend.busy; visible: running; implicitWidth: 26; implicitHeight: 26 }
                Rectangle { implicitWidth: 8; implicitHeight: 8; radius: 4; color: win.s.running ? win.accent : win.muted }
                Label { text: win.s.running ? String(win.s.connections||0)+" peers" : win.s.authenticated ? "Select room" : win.s.opened ? "Paused" : "Offline"; color: win.muted }
                Action { text: win.s.opened ? "Disconnect" : "Connect"; help: win.s.opened ? "Stop P2P and pause Matrix, retaining your room membership" : "Open connection settings"; primary: !win.s.opened
                    enabled: win.ready; onClicked: win.s.opened ? win.confirm("disconnect",{},"Stop P2P and Matrix sync? Your protected session and membership will be retained.") : win.navigate(3) }
            }
        }
        RowLayout {
            Layout.fillWidth: true; spacing: 12
            ColumnLayout {
                Layout.fillWidth: true; spacing: 2
                Heading { text: ["Conversation","Live swarm","Transfers","Settings"][win.tab] }
                Sub { Layout.fillWidth: true; text: ["Private room messages and people","Observe real connections and inspect individual peers","Find offers, manage downloads and monitor recipients","Account, network policy and local security"][win.tab] }
            }
            Label { text: win.s.online ? "Encrypted room" : win.s.running ? "Offline P2P" : win.s.authenticated ? "Matrix connected" : "No active session"; color: win.s.online ? win.accent : win.muted; font.pixelSize: 12 }
        }
        Rectangle {
            Layout.fillWidth: true; implicitHeight: noticeRow.implicitHeight+12; radius: 8
            color: backend.error || win.s.shutdown_unconfirmed ? "#422b36" : "#20382f"
            visible: !!backend.error || !!win.s.poll_error || !!win.s.notice || !!win.s.shutdown_unconfirmed
            RowLayout {
                id: noticeRow; anchors.fill: parent; anchors.margins: 6; spacing: 8
                Label { Layout.fillWidth: true; text: backend.error || win.s.poll_error || win.s.notice || "Restart required after failed shutdown."; textFormat: Text.PlainText
                    wrapMode: Text.Wrap; maximumLineCount: win.statusExpanded ? 6 : 2; elide: Text.ElideRight; color: win.ink }
                Action { text: win.statusExpanded ? "Less" : "Details"; onClicked: win.statusExpanded=!win.statusExpanded; enabled: true }
            }
        }
            StackLayout {
                currentIndex: win.tab; Layout.fillWidth: true; Layout.fillHeight: true
                RowLayout {
                    objectName: "conversationPage"
                    spacing: 10
                    Card {
                        Layout.preferredWidth: win.compact ? 192 : 244; Layout.fillWidth: false; Layout.fillHeight: true
                        ColumnLayout {
                            anchors.fill: parent; anchors.margins: 12; spacing: 10
                            RowLayout {
                                SectionTitle { text: "Rooms" }
                                Label { text: String(win.s.rooms_total || (win.s.rooms||[]).length); color: win.muted }
                            }
                            Action {
                                text: win.s.authenticated ? "+ Open room" : "Connect account"
                                Layout.fillWidth: true; primary: !win.s.online
                                enabled: win.ready && !win.s.running
                                onClicked: win.s.authenticated ? roomSetup.open() : win.navigate(3)
                            }
                            Sub { Layout.fillWidth: true; visible: !!win.s.running; text: "One active room per session. Disconnect to switch rooms." }
                            Rule {}
                            ListView {
                                id: roomList; Layout.fillWidth: true; Layout.fillHeight: true; clip: true; spacing: 4
                                model: backend.roomsModel
                                ScrollBar.vertical: ScrollBar {}
                                delegate: Button {
                                    id: roomEntry; required property var rowData
                                    width: ListView.view.width-8; height: 58
                                    enabled: win.ready && !!win.s.authenticated && !win.s.running
                                    text: rowData.room_id || ""; Accessible.name: text
                                    ToolTip.visible: hovered; ToolTip.text: text; ToolTip.delay: 450
                                    background: Rectangle { radius: 8; color: roomEntry.rowData.room_id===win.s.room_id ? "#275045" : roomEntry.hovered ? win.panel : win.surface; border.color: roomEntry.activeFocus ? win.accent : "transparent" }
                                    contentItem: ColumnLayout {
                                        spacing: 3
                                        Label { text: roomEntry.rowData.invited ? "Invitation" : roomEntry.rowData.room_id===win.s.room_id ? "Active room" : "Joined room"; color: win.accent; font.pixelSize: 11; Layout.fillWidth: true }
                                        Label { text: roomEntry.text; textFormat: Text.PlainText; elide: Text.ElideMiddle; Layout.fillWidth: true; color: win.ink }
                                    }
                                    onClicked: win.confirm("join",{text:rowData.room_id},"Open "+rowData.room_id+"?")
                                }
                                Label { anchors.centerIn: parent; width: parent.width-12; horizontalAlignment: Text.AlignHCenter; wrapMode: Text.Wrap; color: win.muted; visible: roomList.count===0; text: win.s.authenticated ? "No known rooms. Open or create one above." : "Sign in to see your rooms." }
                            }
                            Action { text: "Leave room"; danger: true; Layout.fillWidth: true; visible: !!win.s.online; enabled: win.ready && !!win.s.online; onClicked: win.confirm("quitRoom",{text:win.s.room_id},"Withdraw and permanently leave this room?") }
                        }
                    }
                    Card {
                        Layout.fillHeight: true
                        ColumnLayout {
                            anchors.fill: parent; anchors.margins: 14; spacing: 10
                            RowLayout {
                                ColumnLayout {
                                    Layout.fillWidth: true; spacing: 3
                                    Label { text: win.s.room_id || "No room selected"; Layout.fillWidth: true; elide: Text.ElideMiddle; textFormat: Text.PlainText; font.pixelSize: 16; font.weight: Font.DemiBold; color: win.ink }
                                    Sub { Layout.fillWidth: true; text: win.s.online ? "End-to-end encrypted · "+String(win.s.members_total || (win.s.members||[]).length)+" members" : "Open a session to start messaging" }
                                }
                                Action { text: "Refresh"; help: "Refresh recent room messages"; enabled: win.ready && !!win.s.online; onClicked: win.command("timeline") }
                                Action { text: win.showMembers ? "Hide people" : "People"; enabled: true; onClicked: win.showMembers=!win.showMembers }
                            }
                            Rule {}
                            ListView {
                                id: messages; objectName: "messageTimeline"; Layout.fillWidth: true; Layout.fillHeight: true; clip: true; spacing: 10
                                model: backend.timelineModel; ScrollBar.vertical: ScrollBar {}
                                delegate: Item {
                                    id: messageRow; required property var rowData
                                    width: ListView.view.width-10; height: bubble.implicitHeight+20
                                    property bool own: rowData.sender===win.s.user_id
                                    Rectangle {
                                        width: Math.min(parent.width, Math.max(180,parent.width*0.83)); height: parent.height
                                        anchors.right: messageRow.own ? parent.right : undefined
                                        anchors.left: messageRow.own ? undefined : parent.left
                                        radius: 12; color: messageRow.own ? "#24483f" : win.panel
                                        ColumnLayout {
                                            id: bubble; anchors.left: parent.left; anchors.right: parent.right; anchors.top: parent.top; anchors.margins: 10; spacing: 5
                                            Label { text: messageRow.own ? "You" : messageRow.rowData.sender||""; color: win.accent; font.weight: Font.DemiBold; textFormat: Text.PlainText; elide: Text.ElideRight; Layout.fillWidth: true }
                                            CopyText { text: messageRow.rowData.body||""; Layout.fillWidth: true }
                                            Action { text: "View file offers"; visible: !!messageRow.rowData.file; enabled: true; onClicked: {win.transferTab=0;win.navigate(2)} }
                                        }
                                    }
                                }
                                Column {
                                    visible: messages.count===0; anchors.centerIn: parent; width: parent.width-30; spacing: 12
                                    Label { width: parent.width; horizontalAlignment: Text.AlignHCenter; text: win.s.online ? "Start the conversation" : "Your private workspace"; font.pixelSize: 20; font.weight: Font.DemiBold; color: win.ink; wrapMode: Text.Wrap }
                                    Label { width: parent.width; horizontalAlignment: Text.AlignHCenter; text: win.s.online ? "Messages and shared file offers will appear here." : "Connect a Matrix account and select an encrypted room."; color: win.muted; wrapMode: Text.Wrap }
                                    Action { anchors.horizontalCenter: parent.horizontalCenter; visible: !win.s.online && !win.s.running; text: win.s.authenticated ? "Open a room" : "Connect account"; primary: true; enabled: win.ready; onClicked: win.s.authenticated ? roomSetup.open() : win.navigate(3) }
                                }
                                property bool followTail: true
                                onMovementEnded: followTail = atYEnd
                                onCountChanged: if(count>0 && followTail) Qt.callLater(function(){messages.positionViewAtEnd()})
                            }
                            Action { Layout.alignment: Qt.AlignRight; text: "Jump to latest"; visible: !messages.followTail && messages.count>0; enabled: true; onClicked: {messages.followTail=true;messages.positionViewAtEnd()} }
                            Rectangle {
                                Layout.fillWidth: true; implicitHeight: 92; radius: 10; color: win.bg; border.color: composer.activeFocus ? win.accent : "#394859"
                                ScrollView {
                                    anchors.fill: parent; anchors.margins: 4; clip: true
                                    TextArea {
                                        id: composer; objectName: "messageComposer"
                                        placeholderText: win.s.online ? "Write a message…" : "Join an encrypted room to write a message"
                                        wrapMode: TextEdit.Wrap; selectByMouse: true; enabled: !!win.s.online
                                        background: null
                                        Keys.onPressed: function(event) {
                                            if((event.key===Qt.Key_Return || event.key===Qt.Key_Enter) && (event.modifiers & Qt.ControlModifier)) {
                                                event.accepted=true; win.sendDraft()
                                            }
                                        }
                                    }
                                }
                            }
                            RowLayout {
                                Action { text: "+ Attach file"; help: "Share a file with the current encrypted room"; enabled: win.ready && !!win.s.online; onClicked: win.shareCurrentRoom() }
                                Item { Layout.fillWidth: true }
                                Sub { text: "Ctrl+Enter to send"; visible: !win.compact || !win.showMembers }
                                Action { text: "Send"; primary: true; enabled: win.ready && !!win.s.online && composer.text.trim().length>0; onClicked: win.sendDraft() }
                            }
                        }
                    }
                    Card {
                        visible: win.showMembers; Layout.preferredWidth: win.compact ? 205 : 260; Layout.fillWidth: false; Layout.fillHeight: true
                        ColumnLayout {
                            anchors.fill: parent; anchors.margins: 12; spacing: 10
                            RowLayout {
                                SectionTitle { text: "People" }
                                Action { text: "Close"; enabled: true; onClicked: win.showMembers=false }
                            }
                            Action { text: "+ Invite / authorize"; primary: true; Layout.fillWidth: true; enabled: win.ready && !!win.s.online; onClicked: {userId.clear();inviteDialog.open()} }
                            Field { id: membersSearch; placeholderText: "Search members"; onTextChanged: backend.setFilter("members",text) }
                            ListView {
                                id: memberList; Layout.fillWidth: true; Layout.fillHeight: true; clip: true; spacing: 6
                                model: backend.membersModel; ScrollBar.vertical: ScrollBar {}
                                delegate: Rectangle {
                                    id: person; required property var rowData
                                    width: ListView.view.width-8; height: memberInfo.implicitHeight+16; radius: 8; color: win.panel
                                    ColumnLayout {
                                        id: memberInfo; anchors.left: parent.left; anchors.right: parent.right; anchors.top: parent.top; anchors.margins: 8; spacing: 4
                                        Label { text: person.rowData.display_name || person.rowData.user_id; textFormat: Text.PlainText; elide: Text.ElideRight; Layout.fillWidth: true; font.weight: Font.DemiBold }
                                        Sub { Layout.fillWidth: true; text: person.rowData.user_id || ""; textFormat: Text.PlainText; elide: Text.ElideMiddle; maximumLineCount: 1 }
                                        Sub { Layout.fillWidth: true; text: (person.rowData.trusted?"Authorized · ":"")+person.rowData.membership+" · "+person.rowData.presence; textFormat: Text.PlainText }
                                        Action { text: "Manage"; Layout.fillWidth: true; enabled: win.ready && !!win.s.online; onClicked: {userId.text=person.rowData.user_id;inviteDialog.open()} }
                                    }
                                }
                                Label { anchors.centerIn: parent; width: parent.width-12; visible: memberList.count===0; text: "No matching members"; wrapMode: Text.Wrap; horizontalAlignment: Text.AlignHCenter; color: win.muted }
                            }
                            Rule {}
                            Action { text: "Import roster"; Layout.fillWidth: true; enabled: win.ready && !!win.s.online; onClicked: {win.fileRoom=win.s.room_id;importRoster.open()} }
                            Action { text: "Export roster"; Layout.fillWidth: true; enabled: win.ready && !!win.s.online; onClicked: {win.fileRoom=win.s.room_id;saveRoster.open()} }
                        }
                    }
                }
                // Real connected peers, not invented topology.
                ColumnLayout {
                    spacing: 12
                    RowLayout {
                        Repeater {
                            model: ["Connections","Inventory","Relay admission","Published routes"]
                            delegate: Card {
                                required property string modelData
                                required property int index
                                property string metricValue: String([win.s.connections||0,win.s.inventory_entries||0,win.s.relay_server?"ON":"OFF",win.s.routes===null||win.s.routes===undefined?"—":win.s.routes][index])
                                implicitHeight: 96
                                Column { anchors.centerIn: parent; spacing: 6
                                    Label { text: metricValue; font.pixelSize: 26; color: win.accent }
                                    Sub { text: modelData }
                                }
                            }
                        }
                    }
                    RowLayout {
                        Layout.fillHeight: true
                        Card {
                            Layout.fillHeight: true
                            ColumnLayout {
                                anchors.fill: parent; anchors.margins: 14
                                Label { text: "Local peer · observed links"; font.bold: true }
                                Canvas {
                                    id: graph; Layout.fillWidth: true; Layout.fillHeight: true
                                    property var peers: win.s.peers || []
                                    onPeersChanged: requestPaint()
                                    onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                                    onPaint: {
                                        let c=getContext("2d"); c.clearRect(0,0,width,height)
                                        let x=width/2,y=height/2,rad=Math.max(15,Math.min(x,y)-28)
                                        c.fillStyle="#4cdec5"; c.beginPath(); c.arc(x,y,12,0,Math.PI*2); c.fill()
                                        let active=peers.filter(p=>p.connected)
                                        active.forEach((p,i)=>{
                                            let a=2*Math.PI*i/Math.max(1,active.length)-Math.PI/2
                                            let px=x+rad*Math.cos(a), py=y+rad*Math.sin(a)
                                            c.strokeStyle=p.relayed?"#f0aa55":"#4cdec5"; c.lineWidth=1.5
                                            c.beginPath();c.moveTo(x,y);c.lineTo(px,py);c.stroke()
                                            c.fillStyle=c.strokeStyle;c.beginPath();c.arc(px,py,5,0,Math.PI*2);c.fill()
                                        })
                                    }
                                }
                                Sub { text: "Teal = direct · amber = relayed. Local star only; no inferred remote links." }
                                Sub { text: "Observed direct: "+(win.s.observed_direct||0)+" · relayed: "+(win.s.observed_relayed||0)+" (bounded sample)" }
                                Sub { text: win.s.running && !(win.s.connections||0) ? (win.s.online ? "No connected peers yet. Verify signed room peers and reachable TCP/UDP port." : "Offline mode needs cached room peers or a trusted bootstrap.") : "" }
                            Sub { text: "Network totals sampled every 2.5 seconds; detailed rows only when visible." }
                                CopyText { Layout.fillWidth: true; text: win.s.peer_id||"Not running" }
                            }
                        }
                        Card {
                            Layout.fillHeight: true
                            ColumnLayout {
                                anchors.fill: parent; anchors.margins: 14
                                Label { text: "Peer inspector"; font.bold: true }
                                TextField { id: peerSearch; placeholderText: "Search displayed peers"; Layout.fillWidth: true ; onTextChanged: backend.setFilter("peers",text) }
                                ListView {
                                    Layout.fillWidth: true; Layout.fillHeight: true; clip: true
                                    model: backend.peersModel
                                    delegate: RowLayout {
                                        required property var rowData
                                        width: ListView.view.width
                                        ColumnLayout {
                                            Layout.fillWidth: true
                                            CopyText { text: rowData.id; Layout.fillWidth: true; font.pixelSize: 11 }
                                            Sub { text: rowData.blocked?"Blocked":rowData.connected?(rowData.relayed?"Relayed":"Direct"):"Disconnected" }
                                        }
                                        Action { text: rowData.blocked?"Unblock":"Block"; enabled: win.ready && !!win.s.running; onClicked: win.confirm("block",{text:rowData.id,enabled:!rowData.blocked},"Change local block policy for this peer?") }
                                    }
                                }
                                TextField { id: peerId; placeholderText: "Exact libp2p peer ID"; Layout.fillWidth: true }
                                Action { text: "Inspect peer"; enabled: win.ready && !!win.s.running && peerId.text.length>0; onClicked: win.command("peer",{text:peerId.text}) }
                                Sub { visible: !!win.s.limited; text: "Bounded display: additional records may exist." }
                            }
                        }
                    }
                    Card {
                        implicitHeight: 100
                        ColumnLayout {
                            anchors.fill: parent; anchors.margins: 12
                            Sub { text: "Connection history · recent samples (not throughput)" }
                            Canvas {
                                Layout.fillWidth: true; Layout.fillHeight: true
                                property var samples: win.s.history||[]
                                onSamplesChanged: requestPaint(); onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                                onPaint: {
                                    let c=getContext("2d");c.clearRect(0,0,width,height)
                                    let max=Math.max(1,...samples); c.strokeStyle="#4cdec5";c.lineWidth=2;c.beginPath()
                                    samples.forEach((v,i)=>{let x=i*width/Math.max(1,samples.length-1),y=height-3-v*(height-6)/max;if(i===0)c.moveTo(x,y);else c.lineTo(x,y)})
                                    c.stroke()
                                }
                            }
                        }
                    }
                }
                // Transfer catalogue and local verified state.
                RowLayout {
                    spacing: 12
                    Card {
                        Layout.fillHeight: true
                        ColumnLayout {
                            anchors.fill: parent; anchors.margins: 14
                            RowLayout {
                                Label { text: "Available files"; font.bold: true }
                                Item { Layout.fillWidth: true }
                                Action { text: "Refresh"; enabled: win.ready && !!win.s.running; onClicked: win.command("refresh") }
                            }
                            TextField { id: filesSearch; placeholderText: "Search filenames or IDs"; Layout.fillWidth: true ; onTextChanged: backend.setFilter("catalogue",text) }
                            ListView {
                                Layout.fillWidth: true; Layout.fillHeight: true; clip: true; spacing: 5
                                model: backend.catalogueModel
                                delegate: Action {
                                    required property var rowData
                                    width: ListView.view.width
                                    text: rowData.filename+" · "+win.amount(rowData.size)
                                    enabled: win.ready && !!win.s.running
                                    onClicked: win.command("inspect",{id:rowData.transfer_id})
                                }
                            }
                            CopyText { text: win.s.selected || "Select an offer"; Layout.fillWidth: true }
                            CopyText { text: win.s.seed ? "SHA-256: "+win.s.seed.sha256 : ""; Layout.fillWidth: true }
                            Action { text: "Discover / retry provider search"; enabled: win.ready && !!win.s.running && !!win.s.selected; onClicked: win.command("discover",{id:win.s.selected}) }
                            ComboBox {
                                id: providers; objectName: "providerSelector"; Layout.fillWidth: true
                                property string chosenProvider: ""
                                property string offerId: win.s.selected || ""
                                model: win.s.providers || []
                                onOfferIdChanged: {chosenProvider="";currentIndex=-1}
                                onModelChanged: Qt.callLater(function() {
                                    let i=(win.s.providers||[]).indexOf(chosenProvider)
                                    currentIndex=i
                                    if(i<0) chosenProvider=""
                                })
                                onActivated: chosenProvider=currentText
                            }
                            Action {
                                text: "Download / retry"; primary: true; enabled: win.ready && !!win.s.running && !!win.s.seed && providers.currentIndex>=0 && providers.chosenProvider===providers.currentText
                                onClicked: win.command("download",{id:win.s.selected,provider:providers.chosenProvider})
                            }
                        }
                    }
                    Card {
                        Layout.fillHeight: true
                        ColumnLayout {
                            anchors.fill: parent; anchors.margins: 14
                            Label { text: "Local transfers & seeds"; font.bold: true }
                            ListView {
                                Layout.fillWidth: true; Layout.fillHeight: true; clip: true; spacing: 8
                                model: backend.localModel
                                delegate: Rectangle {
                                    required property var rowData
                                    width: ListView.view.width-8; height: localRow.implicitHeight+20; color: win.panel; radius: 8
                                    ColumnLayout {
                                        id: localRow; anchors.left: parent.left; anchors.right: parent.right; anchors.top: parent.top; anchors.margins: 10
                                        CopyText { text: rowData.transfer_id; Layout.fillWidth: true; font.pixelSize: 11 }
                                        Label { text: (rowData.phase||"Seed")+" · "+win.amount(rowData.completed)+" / "+win.amount(rowData.total) }
                                        ProgressBar { Layout.fillWidth: true; from: 0; to: 1; value: rowData.total>0?Math.min(1,rowData.completed/rowData.total):0 }
                                        RowLayout {
                                            Action { text: "Inspect"; onClicked: win.command("localInspect",{id:rowData.transfer_id}) }
                                            Action { text: "Cancel"; enabled: win.ready && rowData.phase!=="Complete"; onClicked: win.command("cancel",{id:rowData.transfer_id}) }
                                            Action { text: "Stop seed"; enabled: win.ready && !!rowData.seeding; onClicked: win.confirm("stopSeed",{id:rowData.transfer_id},"Stop serving this file?") }
                                            Action { text: "Save verified"; enabled: win.ready && rowData.phase==="Complete"; onClicked: {win.exportId=rowData.transfer_id;saveFile.open()} }
                                        }
                                    }
                                }
                            }
                            Sub { text: "Only Complete plus core receipt verification permits export. Byte counts alone are not completion." }
                            Rectangle { Layout.fillWidth: true; height: 1; color: "#344456" }
                            Label { text: "Remote recipient progress"; font.bold: true }
                            Sub { text: "Recipient-reported status; not a local verified receipt." }
                            ListView {
                                Layout.fillWidth: true; Layout.preferredHeight: 155; clip: true; spacing: 5
                                model: backend.recipientsModel
                                delegate: ColumnLayout {
                                    required property var rowData
                                    width: ListView.view.width
                                    Label { text: rowData.filename || rowData.transfer_id; textFormat: Text.PlainText; elide: Text.ElideRight; Layout.fillWidth: true }
                                    Sub { text: rowData.recipient_peer_id + (rowData.complete ? " · Reported complete" : " · Receiving"); Layout.fillWidth: true; textFormat: Text.PlainText }
                                    ProgressBar { Layout.fillWidth: true; from: 0; to: 1; value: rowData.total_bytes>0 ? Math.min(1,rowData.completed_bytes/rowData.total_bytes) : 0 }
                                    Sub { text: win.amount(rowData.completed_bytes)+" / "+win.amount(rowData.total_bytes) }
                                }
                            }
                        }
                    }
                }
                ScrollView {
                    id: settingsScroll; clip: true
                    ColumnLayout {
                        width: Math.max(700,settingsScroll.availableWidth); spacing: 12
                        Card {
                            implicitHeight: account.implicitHeight+32
                            ColumnLayout {
                                id: account; anchors.left: parent.left; anchors.right: parent.right; anchors.top: parent.top; anchors.margins: 16
                                Label { text: "Account & protected profile"; font.pixelSize: 18; font.bold: true }
                                Sub { text: "The desktop Secret Service protects the profile key. Existing Iced profiles are not imported." }
                                TextField { id: server; placeholderText: "https://matrix.example.org"; Layout.fillWidth: true; enabled: !win.s.opened }
                                TextField { id: username; placeholderText: "Matrix account"; Layout.fillWidth: true; enabled: !win.s.opened }
                                TextField { id: password; placeholderText: "Password"; echoMode: TextInput.Password; Layout.fillWidth: true; enabled: !win.s.opened }
                                RowLayout {
                                    Label { text: "TCP / UDP port" }
                                    SpinBox { id: port; from: 1; to: 65535; value: 4001; editable: true; enabled: !win.s.opened }
                                    CheckBox { id: initialRelay; text: "Relay only on startup"; enabled: !win.s.opened }
                                }
                                RowLayout {
                                    Action { text: "Sign in"; primary: true; enabled: win.ready && !win.s.opened && server.text.length>0 && username.text.length>0 && password.text.length>0
                                        onClicked: if(win.command("login",{server:server.text,user:username.text,password:password.text,port:port.value,relay:initialRelay.checked})) password.clear() }
                                    Action { text: "Restore saved session"; enabled: win.ready && !win.s.opened && server.text.length>0
                                        onClicked: win.command("restore",{server:server.text,user:"",password:"",port:port.value,relay:initialRelay.checked}) }
                                    Action { text: "Offline P2P"; enabled: win.ready && !win.s.opened; onClicked: win.command("offline",{port:port.value,relay:initialRelay.checked}) }
                                }
                                CopyText { text: win.s.profile || "Separate desktop profile"; Layout.fillWidth: true }
                            }
                        }
                        Card {
                            implicitHeight: routing.implicitHeight+32
                            ColumnLayout {
                                id: routing; anchors.left: parent.left; anchors.right: parent.right; anchors.top: parent.top; anchors.margins: 16
                                Label { text: "Network policy"; font.pixelSize: 18; font.bold: true }
                                RowLayout {
                                    Sub { text: "Relay only: "+(win.s.relayOnly?"enabled":"disabled"); Layout.fillWidth: true }
                                    Action { text: win.s.relayOnly?"Direct first":"Relay only"; enabled: win.ready && !!win.s.running; onClicked: win.command("relayOnly",{enabled:!win.s.relayOnly}) }
                                }
                                RowLayout {
                                    Sub { text: "Relay admission: "+(win.s.relay_server?"enabled":"disabled"); Layout.fillWidth: true }
                                    Action { text: win.s.relay_server?"Disable":"Enable"; enabled: win.ready && !!win.s.running; onClicked: win.confirm("relayServer",{enabled:!win.s.relay_server},"Change local relay admission?") }
                                }
                                RowLayout {
                                    Sub { text: "Auto-download: "+(win.s.auto_download?"enabled":"disabled"); Layout.fillWidth: true }
                                    Action { text: win.s.auto_download?"Disable":"Enable"; enabled: win.ready && !!win.s.online; onClicked: win.command("autoDownload",{enabled:!win.s.auto_download}) }
                                }
                                RowLayout {
                                    TextField { id: bootstrap; placeholderText: "libp2p bootstrap multiaddress"; Layout.fillWidth: true }
                                    Action { text: "Bootstrap"; enabled: win.ready && !!win.s.running && bootstrap.text.length>0; onClicked: win.command("bootstrap",{text:bootstrap.text}) }
                                }
                                RowLayout {
                                    Action { text: "Detach Matrix"; enabled: win.ready && !!win.s.online; onClicked: win.confirm("goOffline",{},"Detach Matrix while retaining cached P2P authorization?") }
                                    Action { text: "Suspend offline"; enabled: win.ready && !!win.s.running && !win.s.online; onClicked: win.command("suspend") }
                                    Action { text: "Resume offline"; enabled: win.ready && !!win.s.opened && !win.s.running && !win.s.authenticated; onClicked: win.command("resume") }
                                    Action { text: "Export diagnostics"; enabled: win.ready && !!win.s.opened; onClicked: saveDiagnostics.open() }
                                }
                            }
                        }
                    }
                }
            }
    }
}
