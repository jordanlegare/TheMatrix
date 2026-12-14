import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import QtQuick.Dialogs

ApplicationWindow {
    id: win
    width: 1400; height: 860; minimumWidth: 1080; minimumHeight: 700
    visible: true; title: "TheMatrix · Desktop"
    property color bg: "#0b111b"
    property color surface: "#141e2c"
    property color panel: "#202f40"
    property color accent: "#4cdec5"
    property color muted: "#a3b3c7"
    property color ink: "#edf5fa"
    property int tab: 0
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
    function confirm(op,args,message) {
        confirmOp=op; confirmArgs=args; confirmText=message; confirmation.open()
    }
    function amount(n) {
        let v=Number(n||0), units=["B","KiB","MiB","GiB","TiB"], i=0
        while(v>=1024 && i<units.length-1){v/=1024;++i}
        return v.toFixed(i===0?0:1)+" "+units[i]
    }
    function filtered(rows,q,fields) {
        return (rows||[]).filter(x=>fields.some(k=>String(x[k]||"").toLowerCase().includes(q.toLowerCase())))
    }
    component Heading: Label { font.pixelSize: 25; font.weight: Font.DemiBold; color: win.ink }
    component Sub: Label { color: win.muted; font.pixelSize: 12; wrapMode: Text.Wrap }
    component Card: Rectangle {
        gradient: Gradient {
            GradientStop { position: 0; color: "#1b2939" }
            GradientStop { position: 1; color: win.surface }
        }
        radius: 14; border.color: "#304256"; Layout.fillWidth: true
    }
    component Action: Button {
        id: actionButton
        enabled: win.ready; padding: 9
        property bool primary: false
        background: Rectangle {
            radius: 7
            color: !actionButton.enabled ? "#1a2430" : actionButton.down ? "#285c53" : actionButton.primary ? "#4cdec5" : actionButton.hovered ? "#344b5e" : "#27384b"
            border.color: actionButton.activeFocus ? win.accent : "#3a4d60"
            Behavior on color { ColorAnimation { duration: 120 } }
        }
        contentItem: Label {
            text: actionButton.text; textFormat: Text.PlainText
            color: !actionButton.enabled ? "#74869a" : actionButton.primary && !actionButton.down ? win.bg : win.ink
            horizontalAlignment: Text.AlignHCenter; verticalAlignment: Text.AlignVCenter
            font.weight: Font.DemiBold
        }
    }
    component CopyText: TextEdit {
        readOnly: true; selectByMouse: true; color: win.ink; textFormat: TextEdit.PlainText
        wrapMode: TextEdit.Wrap; selectionColor: win.accent; selectedTextColor: win.bg; font.pixelSize: 13
    }
    Timer { interval: 2500; repeat: true; running: true; onTriggered: if(win.ready && win.s.opened && !confirmation.visible && !shareFile.visible && !importRoster.visible && !saveRoster.visible && !saveFile.visible && !saveDiagnostics.visible) win.command("poll",{tab:win.tab}) }
    Connections {
        target: backend
        function onCompleted(op,ok) {
            if(op==="send" && ok) composer.clear()
            if(op==="disconnect" && win.exitAfterDisconnect) {
                win.exitAfterDisconnect=false
                if(ok) Qt.callLater(function(){win.close()})
            }
            if(op==="disconnect" || op==="quitRoom" || op==="goOffline") {
                composer.clear(); win.fileRoom=""; win.exportId=""; providers.chosenProvider=""; providers.currentIndex=-1
            }
            if(op==="login" || op==="restore") password.clear()
            if(ok && (op==="login" || op==="restore" || op==="join" || op==="create" || op==="restoreRoom")) win.tab=0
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
    RowLayout {
        anchors.fill: parent; anchors.margins: 16; spacing: 16
        Rectangle {
            Layout.preferredWidth: 205; Layout.fillHeight: true; radius: 16; color: win.surface
            ColumnLayout {
                anchors.fill: parent; anchors.margins: 16; spacing: 12
                Label { text: "◈  TheMatrix"; color: win.accent; font.pixelSize: 24; font.bold: true }
                Sub { text: "PRIVATE  /  DECENTRALIZED"; font.letterSpacing: 1.1 }
                Label { text: "DESKTOP EDITION"; color: win.muted; font.pixelSize: 10; font.letterSpacing: 2 }
                Rectangle { Layout.fillWidth: true; height: 1; color: "#344456" }
                Repeater {
                    model: ["◈   Conversation","◎   Live swarm","⇅   Transfers","⚙   Settings"]
                    delegate: Button {
                        required property string modelData
                        required property int index
                        Layout.fillWidth: true; text: modelData; checkable: true; checked: win.tab===index
                        onClicked: win.tab=index
                        background: Rectangle { radius: 8; color: parent.checked ? "#24483f" : parent.hovered ? win.panel : "transparent"; Behavior on color { ColorAnimation { duration: 140 } } }
                        contentItem: Label { text: parent.text; color: parent.checked ? win.accent : win.ink; padding: 10; font.pixelSize: 14 }
                    }
                }
                Item { Layout.fillHeight: true }
                Label { text: win.s.running ? "● Engine running" : "○ Engine idle"; color: win.s.running ? win.accent : win.muted }
                Sub { text: win.s.online ? "Encrypted Matrix room" : win.s.running ? "Offline P2P" : "No active network" }
                Action { text: "Disconnect"; Layout.fillWidth: true; enabled: win.ready && !!win.s.opened; onClicked: win.confirm("disconnect",{},"Stop P2P and Matrix sync? The protected session and room membership are retained.") }
                Sub { text: win.s.shutdown_unconfirmed ? "Restart required after failed shutdown" : "Native Qt 6 · Rust core" }
            }
        }
        ColumnLayout {
            Layout.fillWidth: true; Layout.fillHeight: true; spacing: 12
            RowLayout {
                Layout.fillWidth: true
                ColumnLayout {
                    spacing: 3
                    Heading { text: ["Conversation","Live swarm","File transfers","Settings & security"][win.tab] }
                    Sub { text: ["Encrypted communication workspace","Observed network telemetry · current worker","Discovery, verified progress and room seeding","Profile, connectivity and privacy controls"][win.tab] }
                }
                Item { Layout.fillWidth: true }
                BusyIndicator { running: backend.busy; visible: running; implicitWidth: 30; implicitHeight: 30 }
                Label { text: win.s.phase || "Disconnected"; color: win.accent }
                Sub { text: (win.s.connections||0)+" connections" }
            }
            Rectangle {
                Layout.fillWidth: true; implicitHeight: banner.implicitHeight+18; radius: 8
                color: backend.error ? "#482c38" : "#1e3d38"; visible: !!backend.error || !!win.s.poll_error || !!win.s.notice
                Label { id: banner; anchors.fill: parent; anchors.margins: 9; text: backend.error || win.s.poll_error || win.s.notice || ""; textFormat: Text.PlainText; wrapMode: Text.Wrap }
            }
            StackLayout {
                currentIndex: win.tab; Layout.fillWidth: true; Layout.fillHeight: true
                RowLayout {
                    spacing: 12
                    Card {
                        Layout.preferredWidth: 225; Layout.fillWidth: false; Layout.fillHeight: true
                        ColumnLayout {
                            anchors.fill: parent; anchors.margins: 12
                            Label { text: "Rooms"; font.bold: true }
                            Sub { text: win.s.authenticated ? "Joined and invited rooms" : "Connect in Settings to select a room." }
                            TextField { id: roomInput; placeholderText: "Room ID or alias"; Layout.fillWidth: true }
                            RowLayout {
                                Action { text: "Join"; enabled: win.ready && !!win.s.authenticated && !win.s.running && roomInput.text.length>0; onClicked: win.confirm("join",{text:roomInput.text},"Join this room?") }
                                Action { text: "Create"; enabled: win.ready && !!win.s.authenticated && !win.s.running; onClicked: win.confirm("create",{},"Create an encrypted room?") }
                            }
                            TextField { id: hint; placeholderText: "Saved room SHA-256 hint"; Layout.fillWidth: true }
                            Action { text: "Restore room"; enabled: win.ready && !!win.s.authenticated && !win.s.running && hint.text.length===64; onClicked: win.command("restoreRoom",{text:hint.text}) }
                            ListView {
                                Layout.fillWidth: true; Layout.fillHeight: true; clip: true; spacing: 5
                                model: backend.roomsModel
                                delegate: Action {
                                    required property var rowData
                                    width: ListView.view.width
                                    enabled: win.ready && !win.s.running
                                    text: (rowData.invited?"Invite · ":"")+rowData.room_id
                                    onClicked: win.confirm("join",{text:rowData.room_id},"Join "+rowData.room_id+"?")
                                }
                            }
                            Action { text: "Quit room"; enabled: win.ready && !!win.s.online; onClicked: win.confirm("quitRoom",{text:win.s.room_id},"Withdraw and leave this room?") }
                        }
                    }
                    Card {
                        Layout.fillHeight: true
                        ColumnLayout {
                            anchors.fill: parent; anchors.margins: 14; spacing: 10
                            CopyText { text: win.s.room_id || "No encrypted room selected"; Layout.fillWidth: true; font.pixelSize: 16 }
                            RowLayout {
                                Sub { text: "Recent timeline · select text to copy"; Layout.fillWidth: true }
                                Action { text: "Refresh"; enabled: win.ready && !!win.s.online; onClicked: win.command("timeline") }
                            }
                            Label {
                                Layout.alignment: Qt.AlignHCenter; visible: !(win.s.timeline||[]).length
                                text: win.s.online ? "No recent messages" : "Connect and select an encrypted room to begin."
                                color: win.muted; wrapMode: Text.Wrap
                            }
                            ListView {
                                id: messages; Layout.fillWidth: true; Layout.fillHeight: true; clip: true; spacing: 8
                                model: backend.timelineModel; ScrollBar.vertical: ScrollBar {}
                                delegate: Rectangle {
                                    required property var rowData
                                    width: ListView.view.width-10; height: bubble.implicitHeight+20; radius: 10
                                    color: rowData.sender===win.s.user_id ? "#25443e" : win.panel
                                    ColumnLayout {
                                        id: bubble; anchors.left: parent.left; anchors.right: parent.right; anchors.top: parent.top; anchors.margins: 10
                                        Label { text: rowData.sender||""; color: win.accent; font.bold: true; textFormat: Text.PlainText; elide: Text.ElideRight; Layout.fillWidth: true }
                                        CopyText { text: rowData.body||""; Layout.fillWidth: true }
                                        Sub { visible: !!rowData.file; text: "File offer · inspect in Transfers" }
                                    }
                                }
                                property bool followTail: true
                                onMovementEnded: followTail = atYEnd
                                onCountChanged: if(count>0 && followTail) Qt.callLater(positionViewAtEnd)
                            }
                            Rectangle {
                                Layout.fillWidth: true; implicitHeight: 96; radius: 8; color: win.panel
                                TextArea {
                                    id: composer; objectName: "messageComposer"; anchors.fill: parent; anchors.margins: 6
                                    placeholderText: "Write an encrypted message…"; wrapMode: TextEdit.Wrap
                                    selectByMouse: true; enabled: !!win.s.online
                                }
                            }
                            RowLayout {
                                Action { text: "+ File"; enabled: win.ready && !!win.s.online; onClicked: {win.fileRoom=win.s.room_id; shareFile.open()} }
                                Item { Layout.fillWidth: true }
                                Action { text: "Send"; primary: true; enabled: win.ready && !!win.s.online && composer.text.trim().length>0; onClicked: win.command("send",{text:composer.text}) }
                            }
                        }
                    }
                    Card {
                        Layout.preferredWidth: 225; Layout.fillWidth: false; Layout.fillHeight: true
                        ColumnLayout {
                            anchors.fill: parent; anchors.margins: 12
                            Label { text: "Members"; font.bold: true }
                            TextField { id: membersSearch; placeholderText: "Search members"; Layout.fillWidth: true ; onTextChanged: backend.setFilter("members",text) }
                            ListView {
                                Layout.fillWidth: true; Layout.fillHeight: true; clip: true; spacing: 6
                                model: backend.membersModel
                                delegate: ColumnLayout {
                                    required property var rowData
                                    width: ListView.view.width
                                    Label { text: rowData.display_name || rowData.user_id; textFormat: Text.PlainText; elide: Text.ElideRight; Layout.fillWidth: true }
                                    Sub { text: (rowData.trusted?"Trusted · ":"")+rowData.membership+" · "+rowData.presence; textFormat: Text.PlainText }
                                }
                            }
                            TextField { id: userId; placeholderText: "@user:server"; Layout.fillWidth: true }
                            RowLayout {
                                Action { text: "Trust"; enabled: win.ready && !!win.s.online && userId.text.length>0; onClicked: win.confirm("authorize",{text:userId.text},"Authorize this sender locally?") }
                                Action { text: "Invite"; enabled: win.ready && !!win.s.online && userId.text.length>0; onClicked: win.confirm("invite",{text:userId.text},"Invite this user?") }
                            }
                            Action { text: "Import roster"; enabled: win.ready && !!win.s.online; onClicked: {win.fileRoom=win.s.room_id; importRoster.open()} }
                            Action { text: "Export roster"; enabled: win.ready && !!win.s.online; onClicked: {win.fileRoom=win.s.room_id; saveRoster.open()} }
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
}
