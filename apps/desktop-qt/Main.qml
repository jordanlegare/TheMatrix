import QtQuick
import QtQuick.Controls
import QtQuick.Controls.Fusion as Fusion
import QtQuick.Layouts
import QtQuick.Dialogs

ApplicationWindow {
    id: win
    width: 1440; height: 900; minimumWidth: 960; minimumHeight: 660
    visible: true; title: "TheMatrix · Desktop"
    property color bg: "#0d1019"
    property color surface: "#161a28"
    property color panel: "#22283a"
    property color accent: "#b7a5ff"
    property color mint: "#60e1c1"
    property color edge: "#2c3247"
    property color muted: "#a8b1c9"
    property color ink: "#f2f4ff"
    property bool finding: false
    function findHere() {
        if (tab === 0) {
            finding = true
            messageSearch.forceActiveFocus()
            messageSearch.selectAll()
        } else if (tab === 2 && transferTab === 0) {
            filesSearch.forceActiveFocus()
            filesSearch.selectAll()
        }
    }
    Shortcut { sequence: "Ctrl+F"; enabled: !win.modalOpen && (win.tab===0 || (win.tab===2 && win.transferTab===0)); onActivated: win.findHere() }

    property int tab: 0
    property bool showMembers: false
    property int transferTab: 0
    property bool showSeeds: false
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
    font.family: Qt.platform.os === "windows" ? "Segoe UI" : "Sans Serif"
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
    function fileTitle(id, filename) {
        function usable(name) {
            return name && name.trim() && name !== id
        }
        if (usable(filename)) return filename
        for (let rows of [s.catalogue, s.local, s.recipients]) {
            let match=(rows||[]).find(row=>row.transfer_id===id && usable(row.filename))
            if (match) return match.filename
        }
        return "Filename unavailable"
    }
    function labelPhase(p) { return p ? String(p).replace(/([a-z])([A-Z])/g,"$1 $2") : "Seeding" }
    function canCancel(p) { return ["Preparing","Discovering","Transferring","FallbackPending","Offered"].indexOf(String(p))>=0 }
    function navigate(page) { tab=page }
    function confirm(op,args,message) {
        confirmOp=op; confirmArgs=args; confirmText=message; confirmation.open()
    }
    function amount(n) {
        let v=Number(n||0), units=["B","KiB","MiB","GiB","TiB"], i=0
        while(v>=1024 && i<units.length-1){v/=1024;++i}
        return v.toFixed(i===0?0:1)+" "+units[i]
    }

    // Small, resolution-independent line icons. No theme or external font dependency.
    component Glyph: Canvas {
        id: glyph
        property string symbol: "chat"
        property color stroke: win.muted
        implicitWidth: 20; implicitHeight: 20
        onStrokeChanged: requestPaint()
        onSymbolChanged: requestPaint()
        onPaint: {
            let c = getContext("2d")
            c.reset()
            c.scale(width/24, height/24)
            c.strokeStyle = stroke
            c.lineWidth = 1.8
            c.lineCap = "round"
            c.lineJoin = "round"
            function path(points) {
                c.beginPath()
                c.moveTo(points[0],points[1])
                for(let i=2;i<points.length;i+=2) c.lineTo(points[i],points[i+1])
                c.stroke()
            }
            function ring(x,y,r) {
                c.beginPath(); c.arc(x,y,r,0,Math.PI*2); c.stroke()
            }
            switch(symbol) {
            case "chat":
                path([4,4,20,4,20,16,11,16,5,21,5,16,3,16,3,4,4,4])
                path([8,9,16,9]); path([8,12,13,12]); break
            case "swarm":
                ring(12,5,3); ring(5,18,3); ring(19,18,3)
                path([10,8,6,15]); path([14,8,18,15]); path([8,18,16,18]); break
            case "files":
                path([3,6,9,6,11,9,21,9,21,19,3,19,3,6]); path([3,11,21,11]); break
            case "settings":
                path([3,7,7,7]); ring(10,7,3); path([13,7,21,7])
                path([3,17,12,17]); ring(15,17,3); path([18,17,21,17]); break
            case "search": ring(10,10,6.5); path([15,15,21,21]); break
            case "send": path([3,4,22,12,3,20,6,12,3,4]); path([6,12,15,12]); break
            case "lock": path([5,10,19,10,19,21,5,21,5,10]); path([8,10,8,6,10,3,14,3,16,6,16,10]); path([12,14,12,17]); break
            case "brand": c.lineWidth=3; path([3,18,3,5,12,15,21,5,21,18]); break
            case "clip":
                c.beginPath(); c.moveTo(9,13); c.lineTo(15,7); c.bezierCurveTo(18,4,21,7,18,10)
                c.lineTo(10,18); c.bezierCurveTo(5,23,0,17,5,12); c.lineTo(14,3); c.stroke(); break
            }
        }
    }
    component Avatar: Rectangle {
        id: avatar
        property string identity: ""
        readonly property string shortName: identity.replace(/^[@!#]/,"")
        readonly property color tone: ["#87dcd7","#bca7ff","#ffb699","#8fc7ff","#edacdd"][(shortName.charCodeAt(0)||0)%5]
        implicitWidth: 34; implicitHeight: 34; radius: width/2
        color: Qt.tint(win.surface,Qt.rgba(tone.r,tone.g,tone.b,0.16))
        Label {
            anchors.centerIn: parent; font.bold: true; font.pixelSize: 14
            textFormat: Text.PlainText; color: avatar.tone
            text: avatar.shortName.slice(0,1).toUpperCase() || "#"
        }
    }
    component Search: Field {
        id: searchBox
        leftPadding: 36; rightPadding: 32
        Accessible.name: placeholderText
        Glyph { x: 10; anchors.verticalCenter: parent.verticalCenter; symbol: "search"; width: 17; height: 17 }
        ToolButton {
            anchors.right: parent.right; anchors.verticalCenter: parent.verticalCenter
            text: "×"; font.pixelSize: 18; width: 30; height: 30
            visible: searchBox.text.length > 0
            Accessible.name: "Clear search"
            onClicked: { searchBox.clear(); searchBox.forceActiveFocus() }
        }
        Keys.onEscapePressed: clear()
    }
    component Meter: ProgressBar {
        id: meter
        Layout.fillWidth: true; from: 0; to: 1; padding: 0
        background: Rectangle { implicitHeight: 6; color: "#363e56"; radius: 3 }
        contentItem: Item {
            implicitHeight: 6
            Rectangle {
                height: parent.height; width: parent.width * meter.visualPosition; radius: 3
                color: meter.value >= 1 ? win.mint : win.accent
            }
        }
    }

    component Heading: Label { font.pixelSize: 24; font.weight: Font.DemiBold; color: win.ink; elide: Text.ElideRight; Layout.fillWidth: true }
    component SectionTitle: Label { font.pixelSize: 16; font.weight: Font.DemiBold; color: win.ink; elide: Text.ElideRight; Layout.fillWidth: true }
    component Field: TextField { Layout.fillWidth: true; Layout.minimumWidth: 0; implicitHeight: 38; selectByMouse: true; color: win.ink; placeholderTextColor: "#939eb9"; leftPadding: 12; rightPadding: 12; background: Rectangle { radius: 8; color: win.bg; border.color: parent.activeFocus ? win.accent : "#3a415a" } }
    component Rule: Rectangle { Layout.fillWidth: true; implicitHeight: 1; color: win.edge }
    component FileBadge: Rectangle {
        id: badge
        property string filename: ""
        readonly property string ext: /\.([a-z0-9]{1,5})$/i.test(filename) ? filename.split(".").pop().toUpperCase() : "FILE"
        readonly property color tone: ["PNG","JPG","JPEG","WEBP","GIF"].includes(ext) ? win.mint :
            ["PDF","DOC","DOCX"].includes(ext) ? "#ffac9d" : ["ZIP","TAR","GZ","7Z"].includes(ext) ? "#ffcd80" : win.accent
        implicitWidth: 44; implicitHeight: 44; radius: 10; color: Qt.tint(win.bg,Qt.rgba(tone.r,tone.g,tone.b,0.14))
        Label { anchors.centerIn: parent; text: badge.ext; color: badge.tone; font.pixelSize: 10; font.bold: true }
    }
    component EmptyHint: Item {
        id: emptyHint
        property string heading: ""
        property string explanation: ""
        Layout.fillWidth: true; Layout.fillHeight: true; implicitHeight: 100
        Column { anchors.centerIn: parent; width: Math.max(0,parent.width-24); spacing: 8
            Label { width: parent.width; text: emptyHint.heading; font.pixelSize: 17; font.weight: Font.DemiBold; horizontalAlignment: Text.AlignHCenter; wrapMode: Text.Wrap; color: win.ink }
            Label { width: parent.width; text: emptyHint.explanation; color: win.muted; horizontalAlignment: Text.AlignHCenter; wrapMode: Text.Wrap }
        }
    }
    component SeedOffers: ListView {
        id: offers; Layout.fillWidth: true; Layout.fillHeight: true; clip: true; spacing: 6
        property bool swarm: false
        model: swarm ? backend.swarmModel : backend.catalogueModel; ScrollBar.vertical: ScrollBar {}
        delegate: Button {
            id: offer; required property var rowData
            width: ListView.view.width-8; height: 70; padding: 12
            enabled: win.ready && !!win.s.running
            text: win.fileTitle(rowData.transfer_id, rowData.filename); Accessible.name: text
            ToolTip.visible: hovered; ToolTip.text: text; ToolTip.delay: 500
            background: Rectangle { radius: 8; color: offer.rowData.transfer_id===win.s.selected ? "#37315b" : offer.hovered ? win.panel : win.bg; border.color: offer.activeFocus ? win.accent : "#2c3247" }
            contentItem: RowLayout {
                spacing: 10
                FileBadge { filename: offer.text }
                ColumnLayout {
                    Layout.fillWidth: true; spacing: 3
                    Label { objectName: offers.swarm ? "swarmFilename" : "offerFilename"; text: offer.text; textFormat: Text.PlainText; elide: Text.ElideMiddle; Layout.fillWidth: true; Layout.minimumWidth: 0; font.weight: Font.DemiBold }
                    Sub { Layout.fillWidth: true; text: win.amount(offer.rowData.size); elide: Text.ElideMiddle; maximumLineCount: 1 }
                }
                Label { text: "›"; color: win.muted; font.pixelSize: 20 }
            }
            onClicked: {
                if (win.command("inspect",{id:rowData.transfer_id,filename:rowData.filename}) && offers.swarm) {
                    filesSearch.clear()
                    win.transferTab=0
                    win.navigate(2)
                }
            }
        }
        Label { anchors.centerIn: parent; width: parent.width-24; visible: offers.count===0; text: win.s.running ? "No matching offers. Refresh to request live inventory." : "Connect to a network to browse files."; wrapMode: Text.Wrap; horizontalAlignment: Text.AlignHCenter; color: win.muted }
    }
    component Sub: Label { textFormat: Text.PlainText; color: win.muted; font.pixelSize: 12; wrapMode: Text.Wrap }
    component Card: Rectangle {
        color: win.surface; radius: 16; border.color: win.edge; Layout.fillWidth: true; clip: true

    }
    component Action: Button {
        id: actionButton
        enabled: win.ready; padding: 8; leftPadding: 12; rightPadding: 12
        implicitHeight: 38
        property bool primary: false
        property bool danger: false
        property string help: ""
        property string symbol: ""
        implicitWidth: Math.max(44, contentItem.implicitWidth + leftPadding + rightPadding)
        ToolTip.visible: hovered && help.length > 0
        ToolTip.delay: 450
        ToolTip.text: help
        Accessible.name: text
        background: Rectangle {
            radius: 10
            color: !actionButton.enabled ? "#202537" : actionButton.down ? "#433b71" :
                actionButton.primary ? (actionButton.hovered ? "#d0c5ff" : win.accent) :
                actionButton.danger ? "#3b2432" : actionButton.hovered ? "#343c54" : win.panel
            border.width: actionButton.visualFocus ? 2 : 1
            border.color: actionButton.visualFocus ? win.ink : actionButton.primary && actionButton.enabled ? win.accent : win.edge

            Behavior on color { ColorAnimation { duration: 120 } }
        }
        contentItem: RowLayout {
            spacing: 7
            Item { Layout.fillWidth: true }
            Glyph { visible: actionButton.symbol!==""; symbol: actionButton.symbol; stroke: caption.color; implicitWidth: 17; implicitHeight: 17 }
            Label {
                id: caption; text: actionButton.text; textFormat: Text.PlainText
                color: !actionButton.enabled ? "#98a1bb" : actionButton.primary && !actionButton.down ? win.bg : actionButton.danger ? "#ffb3c0" : win.ink
                horizontalAlignment: Text.AlignHCenter; verticalAlignment: Text.AlignVCenter; elide: Text.ElideRight
                font.weight: Font.DemiBold; Layout.minimumWidth: 0
            }
            Item { Layout.fillWidth: true }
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
                composer.clear(); messageSearch.clear(); roomSearch.clear(); win.finding=false
                win.fileRoom=""; win.exportId=""; providers.chosenProvider=""; providers.currentIndex=-1
            }
            if(op==="login" || op==="restore") password.clear()
            if(ok && (op==="login" || op==="restore" || op==="join" || op==="create" || op==="restoreRoom")) win.tab=0
            if(ok && (op==="join" || op==="create" || op==="restoreRoom")) roomSetup.close()
            if(ok && (op==="invite" || op==="authorize")) inviteDialog.close()
            if(ok && op==="localInspect") win.transferTab=1
        }
    }
    Dialog {
        id: confirmation; width: Math.min(480,win.width-48); title: "Confirm action"; modal: true; anchors.centerIn: parent
        standardButtons: Dialog.Ok | Dialog.Cancel
        contentItem: Label { text: win.confirmText; wrapMode: Text.Wrap; textFormat: Text.PlainText }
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
        anchors.fill: parent; anchors.margins: win.compact ? 10 : 18; spacing: 12
        Rectangle {
            Layout.fillWidth: true; implicitHeight: 58; radius: 12; color: win.surface; border.color: "#2c3247"
            RowLayout {
                anchors.fill: parent; anchors.margins: 10; spacing: 8
                Rectangle {
                    implicitWidth: 34; implicitHeight: 34; radius: 11; color: win.accent
                    Glyph { anchors.centerIn: parent; symbol: "brand"; stroke: win.bg; width: 24; height: 24 }

                }
                Label { text: "TheMatrix"; font.pixelSize: 19; font.weight: Font.DemiBold; color: win.ink }
                Item { implicitWidth: win.compact ? 4 : 18 }
                Repeater {
                    model: ["Chat","Swarm","Files","Settings"]
                    delegate: Button {
                        id: nav
                        required property string modelData
                        required property int index
                        objectName: "nav"+index
                        text: modelData; checkable: true; checked: win.tab===index
                        implicitWidth: navLabel.implicitWidth + 26; implicitHeight: 38
                        onClicked: win.navigate(index)
                        ToolTip.visible: hovered; ToolTip.delay: 500; ToolTip.text: modelData+" · Ctrl+"+(index+1)
                        Accessible.name: modelData
                        background: Rectangle {
                            radius: 10; color: nav.checked ? "#352e55" : nav.hovered ? win.panel : "transparent"
                            border.color: nav.activeFocus ? win.accent : "transparent"
                        }
                        contentItem: RowLayout {
                            id: navLabel; spacing: 7
                            Glyph { symbol: ["chat","swarm","files","settings"][nav.index]; stroke: nav.checked ? win.accent : win.muted }
                            Label { text: nav.text; color: nav.checked ? win.accent : win.ink; font.weight: Font.DemiBold }
                        }
                    }
                }
                Item { Layout.fillWidth: true }
                BusyIndicator { running: backend.busy; visible: running; implicitWidth: 26; implicitHeight: 26 }
                Rectangle { implicitWidth: 8; implicitHeight: 8; radius: 4; color: win.s.running ? win.mint : win.muted }
                Label { text: win.s.running ? String(win.s.connections||0)+" peers" : win.s.authenticated ? "Select room" : win.s.opened ? "Paused" : "Offline"; color: win.muted }
                Action { objectName: "sessionAction"; text: win.s.opened ? "Disconnect" : "Connect"; help: win.s.opened ? "Stop P2P and pause Matrix, retaining your room membership" : "Open connection settings"; primary: !win.s.opened
                    enabled: win.ready; onClicked: win.s.opened ? win.confirm("disconnect",{},"Stop P2P and Matrix sync? Your protected session and membership will be retained.") : win.navigate(3) }
            }
        }
        RowLayout {
            visible: win.tab!==0; Layout.fillWidth: true; spacing: 12
            ColumnLayout {
                Layout.fillWidth: true; spacing: 2
                Heading { text: ["Conversation","Live swarm","Files","Settings"][win.tab] }
                Sub { Layout.fillWidth: true; text: ["","Inspect active connections and individual peers","Browse room files, track downloads and see recipient progress","Manage your account, network and local security"][win.tab] }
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
                        Layout.preferredWidth: win.compact ? 204 : 264; Layout.minimumWidth: Layout.preferredWidth; Layout.maximumWidth: Layout.preferredWidth; Layout.fillWidth: false; Layout.fillHeight: true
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
                            Search { id: roomSearch; objectName: "roomFilter"; visible: !!win.s.authenticated; placeholderText: "Find a room"; onTextChanged: backend.setFilter("rooms",text) }
                                                        Sub { Layout.fillWidth: true; visible: !!win.s.running; text: "Disconnect to switch rooms." }
                            Rule {}
                            ListView {
                                id: roomList; Layout.fillWidth: true; Layout.fillHeight: true; clip: true; spacing: 4
                                boundsBehavior: Flickable.StopAtBounds
                                model: backend.roomsModel
                                ScrollBar.vertical: ScrollBar {}
                                delegate: Button {
                                    id: roomEntry; required property var rowData
                                    width: ListView.view.width-8; height: 58; padding: 8
                                    enabled: win.ready && !!win.s.authenticated && !win.s.running
                                    text: rowData.room_id || ""; Accessible.name: text
                                    ToolTip.visible: hovered; ToolTip.text: text; ToolTip.delay: 450
                                    background: Rectangle { radius: 8; color: roomEntry.rowData.room_id===win.s.room_id ? "#37315b" : roomEntry.hovered ? win.panel : win.surface; border.color: roomEntry.activeFocus ? win.accent : "transparent" }
                                    contentItem: RowLayout {
                                        spacing: 9
                                        Avatar { identity: roomEntry.text }
                                        ColumnLayout {
                                            Layout.fillWidth: true; spacing: 3
                                            Label { text: roomEntry.text; textFormat: Text.PlainText; elide: Text.ElideMiddle; Layout.fillWidth: true; Layout.minimumWidth: 0; color: win.ink; font.weight: Font.DemiBold }
                                            Label { text: roomEntry.rowData.invited ? "Invitation" : roomEntry.rowData.room_id===win.s.room_id ? "Active room" : "Joined"; color: roomEntry.rowData.room_id===win.s.room_id ? win.mint : win.muted; font.pixelSize: 11; Layout.fillWidth: true }
                                        }
                                    }

                                    onClicked: win.confirm("join",{text:rowData.room_id},"Open "+rowData.room_id+"?")
                                }
                                Label { anchors.centerIn: parent; width: parent.width-12; horizontalAlignment: Text.AlignHCenter; wrapMode: Text.Wrap; color: win.muted; visible: roomList.count===0; text: roomSearch.text ? "No matching rooms" : win.s.authenticated ? "No known rooms. Open or create one above." : "Sign in to see your rooms." }
                            }
                            Action { text: "Leave room"; danger: true; Layout.fillWidth: true; visible: !!win.s.online; enabled: win.ready && !!win.s.online; onClicked: win.confirm("quitRoom",{text:win.s.room_id},"Withdraw and permanently leave this room?") }
                        }
                    }
                    Card {
                        Layout.fillHeight: true
                        ColumnLayout {
                            anchors.fill: parent; anchors.margins: 14; spacing: 10
                            RowLayout {
                                Glyph { symbol: win.s.online ? "lock" : "chat"; stroke: win.s.online ? win.mint : win.muted; visible: !win.compact || !win.showMembers }
                                ColumnLayout {
                                    Layout.fillWidth: true; Layout.minimumWidth: 0; spacing: 3
                                    Label { text: win.s.room_id || "No room selected"; Layout.fillWidth: true; elide: Text.ElideMiddle; textFormat: Text.PlainText; font.pixelSize: 16; font.weight: Font.DemiBold; color: win.ink }
                                    Sub { Layout.fillWidth: true; text: win.s.online ? "End-to-end encrypted · "+String(win.s.members_total || (win.s.members||[]).length)+" members" : "Open a session to start messaging" }
                                }
                                ToolButton {
                                    objectName: "findMessages"; Accessible.name: "Find in conversation"
                                    implicitWidth: 36; implicitHeight: 36
                                    contentItem: Glyph { symbol: "search"; stroke: win.finding ? win.accent : win.muted }
                                    ToolTip.visible: hovered; ToolTip.text: "Find messages · Ctrl+F"
                                    onClicked: if(win.finding) { messageSearch.clear(); win.finding=false } else win.findHere()
                                }
                                Action { text: "Refresh"; help: "Refresh recent room messages"; enabled: win.ready && !!win.s.online; onClicked: win.command("timeline") }
                                Action { text: win.showMembers ? "Hide people" : "People"; enabled: true; onClicked: win.showMembers=!win.showMembers }
                            }
                            RowLayout {
                                visible: win.finding; Layout.fillWidth: true
                                Search {
                                    id: messageSearch; objectName: "messageFilter"; placeholderText: "Find text or sender in loaded messages"
                                    onTextChanged: backend.setFilter("timeline",text)
                                    Keys.onEscapePressed: { clear(); win.finding=false; composer.forceActiveFocus() }
                                }
                                Sub { text: messages.count+" shown" }
                                Action { text: "Done"; enabled: true; onClicked: { messageSearch.clear(); win.finding=false; composer.forceActiveFocus() } }
                            }
                            Rule {}
                            ListView {
                                id: messages; objectName: "messageTimeline"; Layout.fillWidth: true; Layout.fillHeight: true; clip: true; spacing: 10
                                boundsBehavior: Flickable.StopAtBounds
                                model: backend.timelineModel; ScrollBar.vertical: ScrollBar {}
                                delegate: Item {
                                    id: messageRow; required property var rowData
                                    width: ListView.view.width-12; height: bubble.implicitHeight+26
                                    property bool own: rowData.sender===win.s.user_id
                                    Avatar { id: portrait; visible: !messageRow.own; identity: messageRow.rowData.sender || ""; anchors.bottom: parent.bottom }
                                    TextMetrics { id: measure; font: messageBody.font; text: String(messageRow.rowData.body||"").slice(0,160) }
                                    Rectangle {
                                        width: Math.min(parent.width-46, Math.max(200, Math.min(parent.width*0.81, measure.advanceWidth+38))); height: parent.height
                                        anchors.leftMargin: messageRow.own ? 0 : 44

                                        anchors.right: messageRow.own ? parent.right : undefined
                                        anchors.left: messageRow.own ? undefined : parent.left
                                        radius: 16; color: messageRow.own ? "#39335e" : win.panel
                                        border.color: messageRow.own ? "#504681" : win.edge
                                        ColumnLayout {
                                            id: bubble; anchors.left: parent.left; anchors.right: parent.right; anchors.top: parent.top; anchors.margins: 13; spacing: 6
                                            Label { text: messageRow.own ? "You" : messageRow.rowData.sender||""; color: messageRow.own ? "#d2c6ff" : portrait.tone; font.pixelSize: 12; font.weight: Font.DemiBold; textFormat: Text.PlainText; elide: Text.ElideMiddle; Layout.fillWidth: true }
                                            CopyText { id: messageBody; text: messageRow.rowData.body||""; Layout.fillWidth: true; Layout.minimumWidth: 0; font.pixelSize: 15 }
                                            Action { symbol: "files"; text: "View file offers"; visible: !!messageRow.rowData.file; enabled: true; onClicked: {win.transferTab=0;win.navigate(2)} }
                                        }
                                    }
                                }
                                Column {
                                    visible: messages.count===0; anchors.centerIn: parent; width: parent.width-30; spacing: 10
                                    Rectangle {
                                        visible: messages.height>214
                                        anchors.horizontalCenter: parent.horizontalCenter; width: 74; height: 74; radius: 26; color: "#302b50"
                                        Glyph { anchors.centerIn: parent; width: 38; height: 38; symbol: messageSearch.text ? "search" : "chat"; stroke: win.accent }
                                        Rectangle {
                                            anchors.right: parent.right; anchors.bottom: parent.bottom; width: 28; height: 28; radius: 14; color: win.mint
                                            Glyph { anchors.centerIn: parent; width: 16; height: 16; symbol: "lock"; stroke: win.bg }
                                        }
                                    }
                                    Label { width: parent.width; horizontalAlignment: Text.AlignHCenter; text: messageSearch.text ? "No matches" : win.s.online ? "Start the conversation" : "Welcome to TheMatrix"; font.pixelSize: 20; font.weight: Font.DemiBold; color: win.ink; wrapMode: Text.Wrap }
                                    Label { width: parent.width; horizontalAlignment: Text.AlignHCenter; text: messageSearch.text ? "Try another sender or phrase." : win.s.online ? "Messages and shared file offers will appear here." : "Sign in to Matrix to chat and share files in an encrypted room."; color: win.muted; wrapMode: Text.Wrap }
                                    Action { anchors.horizontalCenter: parent.horizontalCenter; visible: !win.s.online && !win.s.running; text: win.s.authenticated ? "Open a room" : "Connect account"; primary: true; enabled: win.ready; onClicked: win.s.authenticated ? roomSetup.open() : win.navigate(3) }
                                }
                                property bool followTail: true
                                onMovementEnded: followTail = atYEnd
                                onFlickEnded: followTail = atYEnd
                                onCountChanged: if(count>0 && followTail) Qt.callLater(function(){messages.positionViewAtEnd()})
                            }
                            Action { Layout.alignment: Qt.AlignRight; text: "Jump to latest"; visible: !messages.followTail && messages.count>0; enabled: true; onClicked: {messages.followTail=true;messages.positionViewAtEnd()} }
                            Rectangle {
                                Layout.fillWidth: true; implicitHeight: Math.min(124,Math.max(64,composer.contentHeight+28)); radius: 14; color: win.bg; border.color: composer.activeFocus ? win.accent : win.edge
                                ScrollView {
                                    anchors.fill: parent; anchors.margins: 4; clip: true
                                    TextArea {
                                        id: composer; objectName: "messageComposer"; font.pixelSize: 15; padding: 10
                                        Accessible.name: "Message"; placeholderTextColor: win.muted
                                        placeholderText: win.s.online ? "Write a message…" : "Join an encrypted room to write a message"
                                        Keys.onEscapePressed: if(win.finding) { messageSearch.clear(); win.finding=false }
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
                                Action { symbol: "clip"; text: "Attach file"; help: "Share a file with the current encrypted room"; enabled: win.ready && !!win.s.online; onClicked: win.shareCurrentRoom() }
                                Action { text: "Room files"; symbol: "files"; enabled: true; visible: !win.compact; onClicked: {win.transferTab=0;win.navigate(2)} }
                                Item { Layout.fillWidth: true }
                                Sub { text: "Ctrl+Enter to send"; visible: !win.compact || !win.showMembers }
                                Action { symbol: "send"; text: "Send"; primary: true; enabled: win.ready && !!win.s.online && composer.text.trim().length>0; onClicked: win.sendDraft() }
                            }
                        }
                    }
                    Card {
                        visible: win.showMembers; Layout.preferredWidth: win.compact ? 205 : 260; Layout.minimumWidth: Layout.preferredWidth; Layout.maximumWidth: Layout.preferredWidth; Layout.fillWidth: false; Layout.fillHeight: true
                        ColumnLayout {
                            anchors.fill: parent; anchors.margins: 12; spacing: 10
                            RowLayout {
                                SectionTitle { text: "People" }
                                Action { text: "Close"; enabled: true; onClicked: win.showMembers=false }
                            }
                            Action { text: "+ Invite / authorize"; primary: true; Layout.fillWidth: true; enabled: win.ready && !!win.s.online; onClicked: {userId.clear();inviteDialog.open()} }
                            Search { id: membersSearch; placeholderText: "Search members"; onTextChanged: backend.setFilter("members",text) }
                            ListView {
                                id: memberList; Layout.fillWidth: true; Layout.fillHeight: true; clip: true; spacing: 6
                                model: backend.membersModel; ScrollBar.vertical: ScrollBar {}
                                delegate: Rectangle {
                                    id: person; required property var rowData
                                    width: ListView.view.width-8; height: memberInfo.implicitHeight+16; radius: 8; color: win.panel
                                    ColumnLayout {
                                        id: memberInfo; anchors.left: parent.left; anchors.right: parent.right; anchors.top: parent.top; anchors.margins: 8; spacing: 4
                                        RowLayout {
                                            Avatar { identity: person.rowData.display_name || person.rowData.user_id || ""; implicitWidth: 26; implicitHeight: 26 }
                                            Label { text: person.rowData.display_name || person.rowData.user_id; textFormat: Text.PlainText; elide: Text.ElideRight; Layout.fillWidth: true; Layout.minimumWidth: 0; font.weight: Font.DemiBold }
                                        }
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
                    objectName: "swarmPage"; spacing: 10
                    RowLayout {
                        Repeater {
                            model: ["Connections","Inventory","Relay admission","Published routes"]
                            delegate: Card {
                                required property string modelData
                                required property int index
                                property string metricValue: String([win.s.connections||0,win.s.inventory_entries||0,win.s.relay_server?"ON":"OFF",win.s.routes===null||win.s.routes===undefined?"—":win.s.routes][index])
                                implicitHeight: 76
                                Column { anchors.centerIn: parent; spacing: 6
                                    Label { text: metricValue; font.pixelSize: 24; color: win.accent; font.weight: Font.DemiBold }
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
                                RowLayout {
                                    Action { text: "Map"; Layout.fillWidth: true; primary: !win.showSeeds; enabled: true; onClicked: win.showSeeds=false }
                                    Action { text: "Seeded files"; Layout.fillWidth: true; primary: win.showSeeds; enabled: true; onClicked: win.showSeeds=true }
                                }
                                ColumnLayout {
                                    visible: win.showSeeds; Layout.fillWidth: true; Layout.fillHeight: true
                                    RowLayout {
                                        Sub { Layout.fillWidth: true; text: "Files advertised by room peers" }
                                        Action { text: "Refresh"; enabled: win.ready && !!win.s.running; onClicked: win.command("refresh") }
                                    }
                                    SeedOffers { objectName: "swarmSeeds"; swarm: true }
                                    Sub { Layout.fillWidth: true; visible: !!win.s.catalogue_limited; text: "Additional offers may exist." }
                                }
                                ColumnLayout {
                                    visible: !win.showSeeds; Layout.fillWidth: true; Layout.fillHeight: true
                                    Canvas {
                                        id: graph; Layout.fillWidth: true; Layout.fillHeight: true
                                        property var peers: win.s.peers || []
                                        onPeersChanged: requestPaint()
                                        onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                                        onPaint: {
                                            let c=getContext("2d"); c.clearRect(0,0,width,height)
                                            let x=width/2,y=height/2,rad=Math.max(15,Math.min(x,y)-24)
                                            for(let ring=1;ring<=3;ring++) {c.strokeStyle="#344456";c.lineWidth=1;c.beginPath();c.arc(x,y,rad*ring/3,0,Math.PI*2);c.stroke()}
                                            if(!win.s.running) {c.fillStyle=win.muted;c.font="13px sans-serif";c.textAlign="center";c.fillText("Connect to display live links",x,y+4);return}
                                            c.fillStyle="#73e4ca"; c.beginPath(); c.arc(x,y,11,0,Math.PI*2); c.fill()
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
                                    RowLayout { Layout.fillWidth: true; Rectangle { implicitWidth: 9; implicitHeight: 9; radius: 5; color: win.accent } Sub { text: "Direct" } Rectangle { implicitWidth: 9; implicitHeight: 9; radius: 5; color: "#f0aa55" } Sub { text: "Relayed" } Item { Layout.fillWidth: true } Sub { text: "Local links only" } }
                                    Sub { Layout.fillWidth: true; text: "Observed direct: "+(win.s.observed_direct||0)+" · relayed: "+(win.s.observed_relayed||0)+" (bounded sample)" }
                                    Sub { Layout.fillWidth: true; text: win.s.running && !(win.s.connections||0) ? (win.s.online ? "No connected peers yet. Verify signed room peers and reachable TCP/UDP port." : "Offline mode needs cached room peers or a trusted bootstrap.") : "" }
                            
                                    Sub { text: "LOCAL PEER ID" }
                                    CopyText { Layout.fillWidth: true; text: win.s.peer_id||"Not running"; font.pixelSize: 11 }
                                }
                            }
                        }
                        Card {
                            Layout.fillHeight: true
                            ColumnLayout {
                                anchors.fill: parent; anchors.margins: 14
                                SectionTitle { text: "Peer inspector" }
                                Search { id: peerSearch; placeholderText: "Search peer IDs"; onTextChanged: backend.setFilter("peers",text) }
                                ListView {
                                    Layout.fillWidth: true; Layout.fillHeight: true; clip: true
                                    model: backend.peersModel
                                    delegate: RowLayout {
                                        id: peerEntry; required property var rowData
                                        width: ListView.view.width
                                        ColumnLayout {
                                            Layout.fillWidth: true
                                            Label { text: peerEntry.rowData.id; Layout.fillWidth: true; font.pixelSize: 12; elide: Text.ElideMiddle; textFormat: Text.PlainText; ToolTip.visible: peerHover.hovered; ToolTip.text: text; HoverHandler { id: peerHover } }
                                            Sub { text: peerEntry.rowData.blocked?"Blocked":peerEntry.rowData.connected?(peerEntry.rowData.relayed?"Relayed":"Direct"):"Disconnected"; color: peerEntry.rowData.connected && !peerEntry.rowData.relayed ? win.accent : win.muted }
                                        }
                                        Action { text: "Inspect"; enabled: win.ready && !!win.s.running; onClicked: {peerId.text=peerEntry.rowData.id;win.command("peer",{text:peerEntry.rowData.id})} }
                                        Action { danger: !rowData.blocked; text: rowData.blocked?"Unblock":"Block"; enabled: win.ready && !!win.s.running; onClicked: win.confirm("block",{text:rowData.id,enabled:!rowData.blocked},"Change local block policy for this peer?") }
                                    }
                                }
                                Rule {}
                                Field { id: peerId; placeholderText: "Exact libp2p peer ID" }
                                Action { objectName: "peerInspector"; text: "Inspect by ID"; Layout.fillWidth: true; enabled: win.ready && !!win.s.running && peerId.text.trim().length>0; onClicked: win.command("peer",{text:peerId.text.trim()}) }
                                Sub { Layout.fillWidth: true; visible: !!win.s.limited; text: "Bounded display: additional records may exist." }
                            }
                        }
                    }
                    Card {
                        implicitHeight: 86
                        ColumnLayout {
                            anchors.fill: parent; anchors.margins: 12
                            Sub { text: "Connection history · recent samples (not throughput)" }
                            Canvas {
                                Layout.fillWidth: true; Layout.fillHeight: true
                                property var samples: win.s.history||[]
                                onSamplesChanged: requestPaint(); onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                                onPaint: {
                                    let c=getContext("2d");c.clearRect(0,0,width,height)
                                    let max=1; samples.forEach(v=>max=Math.max(max,v)); c.strokeStyle="#4cdec5";c.lineWidth=2;c.beginPath()
                                    samples.forEach((v,i)=>{let x=i*width/Math.max(1,samples.length-1),y=height-3-v*(height-6)/max;if(i===0)c.moveTo(x,y);else c.lineTo(x,y)})
                                    c.stroke()
                                }
                            }
                        }
                    }
                }
                // Keep unrelated actions in their own transfer context.
                ColumnLayout {
                    objectName: "transfersPage"; spacing: 10
                    RowLayout {
                        Layout.fillWidth: true; spacing: 8
                        RowLayout {
                            Layout.fillWidth: true; spacing: 5
                            Repeater {
                                model: ["Available files","My transfers","Recipients"]
                                delegate: Action {
                                    required property string modelData
                                    required property int index
                                    text: modelData; Layout.fillWidth: true
                                    primary: win.transferTab===index; enabled: true
                                    onClicked: win.transferTab=index
                                }
                            }
                        }
                        Action { text: "Refresh offers"; visible: win.transferTab===0; enabled: win.ready && !!win.s.running; onClicked: win.command("refresh") }
                        Action { symbol: "clip"; text: "Share file"; primary: true; enabled: win.ready && !!win.s.online; onClicked: win.shareCurrentRoom() }
                    }
                    StackLayout {
                        Layout.fillWidth: true; Layout.fillHeight: true; currentIndex: win.transferTab
                        RowLayout {
                            spacing: 10
                            Card {
                                Layout.fillHeight: true; Layout.minimumWidth: 290; Layout.preferredWidth: 520
                                ColumnLayout {
                                    anchors.fill: parent; anchors.margins: 14; spacing: 10
                                    SectionTitle { text: "Room file catalogue" }
                                    Sub { Layout.fillWidth: true; text: "Select an offer to inspect its digest and choose a provider." }
                                    Search { id: filesSearch; objectName: "fileFilter"; placeholderText: "Search filename or transfer ID"; onTextChanged: backend.setFilter("catalogue",text) }
                                    Rule {}
                                    SeedOffers {}
                                    Sub { Layout.fillWidth: true; visible: !!win.s.catalogue_limited; text: "Additional offers may exist." }
                                }
                            }
                            Card {
                                Layout.fillHeight: true; Layout.minimumWidth: 295; Layout.preferredWidth: 380
                                ColumnLayout {
                                    anchors.fill: parent; anchors.margins: 16; spacing: 12
                                    SectionTitle { text: "Download details" }
                                    EmptyHint { visible: !win.s.seed; heading: "Choose a file"; explanation: "Select a live offer from the catalogue. Its details and provider controls will appear here." }
                                    ScrollView {
                                        Layout.fillWidth: true; Layout.fillHeight: true; clip: true; visible: !!win.s.seed
                                        id: offerScroll; contentWidth: availableWidth
                                        ColumnLayout {
                                            width: offerScroll.availableWidth; spacing: 10
                                            RowLayout {
                                                FileBadge { filename: win.fileTitle(win.s.selected, win.s.seed && win.s.seed.filename) }
                                                ColumnLayout {
                                                    Layout.fillWidth: true; Layout.minimumWidth: 0; spacing: 4
                                                    Label { Layout.fillWidth: true; Layout.minimumWidth: 0; textFormat: Text.PlainText; text: win.fileTitle(win.s.selected, win.s.seed && win.s.seed.filename); elide: Text.ElideMiddle; font.weight: Font.DemiBold }
                                                    Sub { text: win.s.seed ? win.amount(win.s.seed.size) : ""; color: win.mint }
                                                }
                                            }
                                            Rule {}
                                            SectionTitle { text: "Provider" }
                                            Sub { Layout.fillWidth: true; text: "Choose a peer listed in the current offer." }

                                            ComboBox {
                                                id: providers; objectName: "providerSelector"; Layout.fillWidth: true; Layout.minimumWidth: 0
                                                implicitHeight: 38; Accessible.name: "Download provider"
                                                background: Rectangle { radius: 9; color: win.bg; border.color: providers.activeFocus ? win.accent : win.edge }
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
                                                displayText: currentIndex<0 ? "Select a provider" : currentText
                                                contentItem: Label { text: providers.displayText; color: win.ink; leftPadding: 10; rightPadding: 28; verticalAlignment: Text.AlignVCenter; elide: Text.ElideMiddle; textFormat: Text.PlainText }
                                                ToolTip.visible: hovered && currentIndex>=0; ToolTip.text: currentText
                                            }
                                            Action { text: "Find providers"; Layout.fillWidth: true; enabled: win.ready && !!win.s.running && !!win.s.seed && !!win.s.selected; onClicked: win.command("discover",{id:win.s.selected}) }
                                            Sub { Layout.fillWidth: true; visible: !!providers.chosenProvider && !!win.s.seed && (win.s.seed.providers||[]).indexOf(providers.chosenProvider)<0; text: "This discovered peer is not in the current offer. Refresh and inspect the offer again before downloading." }
                                            Rule {}
                                            Sub { text: "Transfer ID" }
                                            CopyText { Layout.fillWidth: true; text: win.s.seed ? win.s.selected||"" : "" }
                                            Sub { text: "SHA-256 · authenticated offer" }
                                            CopyText { Layout.fillWidth: true; text: win.s.seed ? win.s.seed.sha256||"" : ""; font.pixelSize: 12 }
                                        }
                                    }
                                    Action { text: "Download / retry"; primary: true; Layout.fillWidth: true; visible: !!win.s.seed
                                        enabled: win.ready && !!win.s.running && !!win.s.seed && providers.currentIndex>=0 && providers.chosenProvider===providers.currentText && (win.s.seed.providers||[]).indexOf(providers.chosenProvider)>=0
                                        onClicked: win.command("download",{id:win.s.selected,provider:providers.chosenProvider}) }
                                }
                            }
                        }
                        RowLayout {
                            spacing: 10
                            Card {
                                Layout.fillHeight: true; Layout.minimumWidth: 290; Layout.preferredWidth: 520
                                ColumnLayout {
                                    anchors.fill: parent; anchors.margins: 14; spacing: 10
                                    SectionTitle { text: "Local downloads & seeds" }
                                    Sub { Layout.fillWidth: true; text: "Choose a transfer to manage its lifecycle or save a verified copy." }
                                    ListView {
                                        id: localList; Layout.fillWidth: true; Layout.fillHeight: true; clip: true; spacing: 8
                                        model: backend.localModel; ScrollBar.vertical: ScrollBar {}
                                        delegate: Button {
                                            id: localEntry; required property var rowData
                                            width: ListView.view.width-8; height: 96; padding: 12
                                            text: win.fileTitle(rowData.transfer_id, rowData.filename); enabled: win.ready && !!win.s.running
                                            Accessible.name: "Inspect transfer "+text
                                            ToolTip.visible: hovered; ToolTip.text: localEntry.text; ToolTip.delay: 450
                                            background: Rectangle { radius: 9; color: localEntry.rowData.transfer_id===win.s.selected ? "#37315b" : localEntry.hovered ? win.panel : win.bg; border.color: localEntry.activeFocus ? win.accent : "#2c3247" }
                                            contentItem: ColumnLayout {
                                                spacing: 6
                                                RowLayout {
                                                    FileBadge { filename: localEntry.text; implicitHeight: 28; implicitWidth: 38 }
                                                    Label { objectName: localEntry.rowData.seeding ? "seedFilename" : "localFilename"; text: localEntry.text; textFormat: Text.PlainText; elide: Text.ElideMiddle; Layout.fillWidth: true; Layout.minimumWidth: 0; font.weight: Font.DemiBold }
                                                    Label { text: win.labelPhase(localEntry.rowData.phase); color: localEntry.rowData.phase==="Complete" ? win.accent : win.muted; font.pixelSize: 12 }
                                                }
                                                Meter { value: localEntry.rowData.total>0?Math.min(1,localEntry.rowData.completed/localEntry.rowData.total):0 }
                                                Sub { Layout.fillWidth: true; text: (localEntry.rowData.total>0 ? Math.min(100,Math.floor(100*localEntry.rowData.completed/localEntry.rowData.total))+"% · " : "")+win.amount(localEntry.rowData.completed)+" / "+win.amount(localEntry.rowData.total)+(localEntry.rowData.seeding?" · Seeding":""); maximumLineCount: 1; elide: Text.ElideRight }
                                            }
                                            onClicked: win.command("localInspect",{id:rowData.transfer_id})
                                        }
                                        Label { anchors.centerIn: parent; width: parent.width-24; visible: localList.count===0; text: "No local downloads or seeds"; wrapMode: Text.Wrap; horizontalAlignment: Text.AlignHCenter; color: win.muted }
                                    }
                                }
                            }
                            Card {
                                Layout.fillHeight: true; Layout.minimumWidth: 295; Layout.preferredWidth: 380
                                ColumnLayout {
                                    anchors.fill: parent; anchors.margins: 16; spacing: 10
                                    SectionTitle { text: "Manage transfer" }
                                    EmptyHint { visible: !win.s.localSelected; heading: "Select a transfer"; explanation: "Available actions depend on the current Rust transfer state." }
                                    ColumnLayout {
                                        Layout.fillWidth: true; Layout.fillHeight: true; visible: !!win.s.localSelected; spacing: 10
                                        Label { id: managedFile; objectName: "managedFilename"; Layout.fillWidth: true; text: win.s.localSelected ? win.fileTitle(win.s.localSelected.transfer_id, win.s.localSelected.filename) : ""; textFormat: Text.PlainText; elide: Text.ElideMiddle; font.weight: Font.DemiBold }
                                        Sub { Layout.fillWidth: true; text: "TRANSFER ID" }
                                        CopyText { Layout.fillWidth: true; text: win.s.localSelected ? win.s.localSelected.transfer_id : ""; font.pixelSize: 12 }
                                        Label { text: win.s.localSelected ? win.labelPhase(win.s.localSelected.phase) : ""; font.pixelSize: 22; color: win.accent }
                                        Meter { value: win.s.localSelected && win.s.localSelected.total>0 ? Math.min(1,win.s.localSelected.completed/win.s.localSelected.total) : 0 }
                                        Sub { Layout.fillWidth: true; text: win.s.localSelected ? win.amount(win.s.localSelected.completed)+" / "+win.amount(win.s.localSelected.total) : "" }
                                        Rule {}
                                        Action { text: "Save verified copy"; primary: true; Layout.fillWidth: true; visible: !!win.s.localSelected && win.s.localSelected.phase==="Complete"; enabled: win.ready && !!win.s.running; onClicked: {win.exportId=win.s.localSelected.transfer_id;saveFile.open()} }
                                        Action { objectName: "localTransferActions"; text: "Cancel download"; danger: true; Layout.fillWidth: true; visible: !!win.s.localSelected && win.canCancel(win.s.localSelected.phase); enabled: win.ready && !!win.s.running; onClicked: win.confirm("cancel",{id:win.s.localSelected.transfer_id},"Cancel the download of “"+managedFile.text+"”?") }
                                        Action { text: "Stop seeding"; danger: true; Layout.fillWidth: true; visible: !!win.s.localSelected && !!win.s.localSelected.seeding; enabled: win.ready && !!win.s.running; onClicked: win.confirm("stopSeed",{id:win.s.localSelected.transfer_id},"Stop seeding “"+managedFile.text+"”?") }
                                        Sub { Layout.fillWidth: true; text: "Only a completed transfer with a verified core receipt can be exported. A recipient report alone is not a receipt." }
                                        Item { Layout.fillHeight: true }
                                    }
                                }
                            }
                        }
                        Card {
                            Layout.fillHeight: true
                            ColumnLayout {
                                anchors.fill: parent; anchors.margins: 16; spacing: 10
                                SectionTitle { text: "Recipient-reported progress" }
                                Sub { Layout.fillWidth: true; text: "Reports from remote recipients, not local verified receipts. Reports can be delayed." }
                                ListView {
                                    id: recipientList; objectName: "recipientReports"; Layout.fillWidth: true; Layout.fillHeight: true; clip: true; spacing: 8
                                    model: backend.recipientsModel; ScrollBar.vertical: ScrollBar {}
                                    delegate: Rectangle {
                                        id: recipient; required property var rowData
                                        width: ListView.view.width-8; height: recipientInfo.implicitHeight+24; radius: 9; color: win.bg; border.color: "#2c3247"
                                        ColumnLayout {
                                            id: recipientInfo; anchors.left: parent.left; anchors.right: parent.right; anchors.top: parent.top; anchors.margins: 12; spacing: 7
                                            RowLayout {
                                                Label { objectName: "recipientFilename"; text: win.fileTitle(recipient.rowData.transfer_id, recipient.rowData.filename); textFormat: Text.PlainText; Layout.fillWidth: true; elide: Text.ElideRight; font.weight: Font.DemiBold }
                                                Label { text: recipient.rowData.complete ? "Reported complete" : "Receiving"; color: recipient.rowData.complete ? win.accent : win.muted }
                                            }
                                            CopyText { Layout.fillWidth: true; text: recipient.rowData.recipient_peer_id; font.pixelSize: 12 }
                                            Meter { value: recipient.rowData.total_bytes>0 ? Math.min(1,recipient.rowData.completed_bytes/recipient.rowData.total_bytes) : 0 }
                                            Sub { Layout.fillWidth: true; text: win.amount(recipient.rowData.completed_bytes)+" / "+win.amount(recipient.rowData.total_bytes) }
                                        }
                                    }
                                    Label { anchors.centerIn: parent; width: parent.width-24; visible: recipientList.count===0; text: "No recipient reports received"; wrapMode: Text.Wrap; horizontalAlignment: Text.AlignHCenter; color: win.muted }
                                }
                            }
                        }
                    }
                }
                ScrollView {
                    objectName: "settingsPage"; id: settingsScroll; clip: true
                    contentWidth: availableWidth
                    ScrollBar.horizontal.policy: ScrollBar.AlwaysOff
                    ColumnLayout {
                        width: settingsScroll.availableWidth; spacing: 12
                        GridLayout {
                            Layout.fillWidth: true; columns: win.width>=1120 ? 2 : 1; columnSpacing: 12; rowSpacing: 12
                            Card {
                                Layout.fillWidth: true; Layout.alignment: Qt.AlignTop
                                implicitHeight: account.implicitHeight+32
                                ColumnLayout {
                                    id: account; anchors.left: parent.left; anchors.right: parent.right; anchors.top: parent.top; anchors.margins: 16; spacing: 10
                                    RowLayout {
                                        Glyph { symbol: "lock"; stroke: win.mint }
                                        SectionTitle { text: "Account & session" }
                                    }
                                    Sub { Layout.fillWidth: true; text: win.s.opened ? "Disconnect before changing account or startup options." : "Connect to your Matrix homeserver, or restore a protected session." }
                                    Label { text: "Homeserver"; color: win.muted }
                                    Field { id: server; objectName: "accountSettings"; placeholderText: "https://matrix.example.org"; enabled: !win.s.opened }
                                    Label { text: "Matrix account"; color: win.muted }
                                    Field { id: username; placeholderText: "@user:server"; enabled: !win.s.opened }
                                    Label { text: "Password"; color: win.muted }
                                    Field { id: password; placeholderText: "Password"; echoMode: TextInput.Password; enabled: !win.s.opened }
                                    Action { text: "Sign in"; primary: true; Layout.fillWidth: true; enabled: win.ready && !win.s.opened && server.text.trim().length>0 && username.text.trim().length>0 && password.text.length>0
                                        onClicked: if(win.command("login",{server:server.text.trim(),user:username.text.trim(),password:password.text,port:port.value,relay:initialRelay.checked})) password.clear() }
                                    Action { text: "Restore saved session"; Layout.fillWidth: true; enabled: win.ready && !win.s.opened && server.text.trim().length>0
                                        onClicked: win.command("restore",{server:server.text.trim(),user:"",password:"",port:port.value,relay:initialRelay.checked}) }
                                    Rule {}
                                    Action { text: "Start offline P2P"; Layout.fillWidth: true; enabled: win.ready && !win.s.opened; onClicked: win.command("offline",{port:port.value,relay:initialRelay.checked}) }
                                    Sub { Layout.fillWidth: true; text: "Offline mode uses cached authorization or explicitly trusted bootstrap peers." }
                                }
                            }
                            Card {
                                Layout.fillWidth: true; Layout.alignment: Qt.AlignTop
                                implicitHeight: startup.implicitHeight+32
                                ColumnLayout {
                                    id: startup; anchors.left: parent.left; anchors.right: parent.right; anchors.top: parent.top; anchors.margins: 16; spacing: 10
                                    RowLayout {
                                        Glyph { symbol: "settings"; stroke: win.accent }
                                        SectionTitle { text: "Startup & connectivity" }
                                    }
                                    Sub { Layout.fillWidth: true; text: "Direct-first prefers TCP/QUIC and can fall back to a signed relay route. Port changes apply to the next session." }
                                    RowLayout {
                                        Layout.fillWidth: true
                                        Label { text: "TCP / UDP listen port"; Layout.fillWidth: true; wrapMode: Text.Wrap }
                                        SpinBox { id: port; from: 1; to: 65535; value: 4001; editable: true; enabled: !win.s.opened }
                                    }
                                    Switch { id: initialRelay; text: "Relay-only on startup"; enabled: !win.s.opened }
                                    Rule {}
                                    SectionTitle { text: "Current session" }
                                    Sub { Layout.fillWidth: true; text: "Engine: "+(win.s.phase||"Disconnected")+" · "+(win.s.connections||0)+" observed peers" }
                                    Sub { Layout.fillWidth: true; text: "Routing: "+(win.s.relayOnly?"Relay only":"Direct first") }
                                    Action { text: win.s.relayOnly?"Use direct-first routing":"Use relay-only routing"; Layout.fillWidth: true; enabled: win.ready && !!win.s.running; onClicked: win.command("relayOnly",{enabled:!win.s.relayOnly}) }
                                    Sub { Layout.fillWidth: true; text: "Relay server admission: "+(win.s.relay_server?"Enabled":"Disabled")+" · local relay capacity is independent of routing." }
                                    Action { text: win.s.relay_server?"Disable relay serving":"Enable relay serving"; Layout.fillWidth: true; enabled: win.ready && !!win.s.running; onClicked: win.confirm("relayServer",{enabled:!win.s.relay_server},"Change local relay admission?") }
                                }
                            }
                            Card {
                                Layout.fillWidth: true; Layout.alignment: Qt.AlignTop
                                implicitHeight: transfersSettings.implicitHeight+32
                                ColumnLayout {
                                    id: transfersSettings; anchors.left: parent.left; anchors.right: parent.right; anchors.top: parent.top; anchors.margins: 16; spacing: 10
                                    SectionTitle { text: "Files & privacy" }
                                    Sub { Layout.fillWidth: true; text: "Automatic downloads are "+(win.s.auto_download?"enabled":"disabled")+". Rust retains the room authorization and verification checks." }
                                    Action { text: win.s.auto_download?"Disable automatic downloads":"Enable automatic downloads"; Layout.fillWidth: true; enabled: win.ready && !!win.s.online; onClicked: win.command("autoDownload",{enabled:!win.s.auto_download}) }
                                    Rule {}
                                    SectionTitle { text: "Protected desktop profile" }
                                    Sub { Layout.fillWidth: true; text: "Your identity key is protected by "+profileProtection+". Keep the existing protected credential and profile when upgrading." }
                                    CopyText { text: win.s.profile || "Profile path available after opening a session"; Layout.fillWidth: true; font.pixelSize: 12 }
                                }
                            }
                            Card {
                                Layout.fillWidth: true; Layout.alignment: Qt.AlignTop
                                implicitHeight: advanced.implicitHeight+32
                                ColumnLayout {
                                    id: advanced; anchors.left: parent.left; anchors.right: parent.right; anchors.top: parent.top; anchors.margins: 16; spacing: 10
                                    SectionTitle { text: "Advanced network & lifecycle" }
                                    Sub { Layout.fillWidth: true; text: "Only add a bootstrap address you explicitly trust." }
                                    Field { id: bootstrap; placeholderText: "/ip4/…/tcp/…/p2p/…" }
                                    Action { text: "Add trusted bootstrap"; Layout.fillWidth: true; enabled: win.ready && !!win.s.running && bootstrap.text.trim().length>0; onClicked: win.confirm("bootstrap",{text:bootstrap.text.trim()},"Trust and dial this bootstrap peer?") }
                                    Rule {}
                                    Action { text: "Detach Matrix (keep P2P)"; Layout.fillWidth: true; enabled: win.ready && !!win.s.online; onClicked: win.confirm("goOffline",{},"Detach Matrix while retaining cached P2P authorization?") }
                                    Action { text: "Suspend offline worker"; Layout.fillWidth: true; enabled: win.ready && !!win.s.running && !win.s.online; onClicked: win.command("suspend") }
                                    Action { text: "Resume offline worker"; Layout.fillWidth: true; enabled: win.ready && !!win.s.opened && !win.s.running && !win.s.authenticated; onClicked: win.command("resume") }
                                    Action { text: "Export redacted diagnostics"; Layout.fillWidth: true; enabled: win.ready && !!win.s.opened; onClicked: saveDiagnostics.open() }
                                }
                            }
                        }
                    }
                }
            }
    }
}
