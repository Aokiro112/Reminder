package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log"
	"net/http"
	"os"
	"os/signal"
	"path/filepath"
	"strings"
	"syscall"
	"time"

	"github.com/joho/godotenv"
	"github.com/mdp/qrterminal/v3"
	"go.mau.fi/whatsmeow"
	"go.mau.fi/whatsmeow/proto/waE2E"
	"go.mau.fi/whatsmeow/store/sqlstore"
	"go.mau.fi/whatsmeow/types"
	"go.mau.fi/whatsmeow/types/events"
	waLog "go.mau.fi/whatsmeow/util/log"
	_ "modernc.org/sqlite"
)

type bridgeApp struct {
	client *whatsmeow.Client
	inbox  *InboxStore
}

func main() {
	loadEnv()

	host := envOr("AOKIRO_WA_BRIDGE_HOST", "127.0.0.1")
	port := envOr("AOKIRO_WA_BRIDGE_PORT", "8767")
	sessionPath := envOr("AOKIRO_WA_DB_PATH", defaultSessionPath())
	inboxPath := filepath.Join(filepath.Dir(sessionPath), "wa-inbox.db")

	if err := os.MkdirAll(filepath.Dir(sessionPath), 0o755); err != nil {
		log.Fatalf("failed to create wa session dir: %v", err)
	}

	inbox, err := OpenInboxStore(inboxPath)
	if err != nil {
		log.Fatalf("failed to open inbox store: %v", err)
	}
	defer inbox.Close()

	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()

	dsn := fmt.Sprintf("file:%s?_pragma=foreign_keys(1)&_pragma=busy_timeout(5000)&_pragma=journal_mode(WAL)", sessionPath)
	container, err := sqlstore.New(ctx, "sqlite", dsn, waLog.Noop)
	if err != nil {
		log.Fatalf("failed to open whatsmeow sqlstore: %v", err)
	}
	defer container.Close()

	deviceStore, err := container.GetFirstDevice(ctx)
	if err != nil {
		log.Fatalf("failed to get whatsmeow device: %v", err)
	}

	client := whatsmeow.NewClient(deviceStore, waLog.Stdout("wa", "WARN", true))
	app := &bridgeApp{client: client, inbox: inbox}
	client.AddEventHandler(app.handleEvent)

	if client.Store.ID == nil {
		qrChan, err := client.GetQRChannel(ctx)
		if err != nil {
			log.Fatalf("failed to get QR channel: %v", err)
		}
		if err := client.Connect(); err != nil {
			log.Fatalf("failed to connect for QR login: %v", err)
		}
		go func() {
			for evt := range qrChan {
				if evt.Event == "code" {
					fmt.Println("\nScan this QR code in WhatsApp -> Linked Devices:")
					qrterminal.GenerateHalfBlock(evt.Code, qrterminal.L, os.Stdout)
				} else {
					log.Printf("WhatsApp QR login event: %s", evt.Event)
				}
			}
		}()
	} else {
		if err := client.Connect(); err != nil {
			log.Printf("initial WhatsApp connect warning: %v", err)
		}
	}

	mux := http.NewServeMux()
	mux.HandleFunc("GET /health", app.handleHealth)
	mux.HandleFunc("GET /unread", app.handleUnread)
	mux.HandleFunc("POST /clear-unread", app.handleClearUnread)

	addr := fmt.Sprintf("%s:%s", host, port)
	srv := &http.Server{Addr: addr, Handler: mux}

	go func() {
		log.Printf("wa-bridge listening on http://%s", addr)
		if err := srv.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
			log.Fatalf("http server error: %v", err)
		}
	}()

	sigCh := make(chan os.Signal, 1)
	signal.Notify(sigCh, syscall.SIGINT, syscall.SIGTERM)
	<-sigCh

	log.Println("shutting down wa-bridge...")
	shutCtx, shutCancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer shutCancel()
	_ = srv.Shutdown(shutCtx)
	client.Disconnect()
}

func (a *bridgeApp) handleHealth(w http.ResponseWriter, r *http.Request) {
	writeJSON(w, http.StatusOK, map[string]any{
		"status":    "ok",
		"logged_in": a.client.Store.ID != nil,
		"connected": a.client.IsConnected(),
	})
}

func (a *bridgeApp) handleUnread(w http.ResponseWriter, r *http.Request) {
	connected := a.client.Store.ID != nil && a.client.IsConnected()
	res, err := a.inbox.GetUnread(connected)
	if err != nil {
		writeJSON(w, http.StatusInternalServerError, map[string]string{"error": err.Error()})
		return
	}
	writeJSON(w, http.StatusOK, res)
}

func (a *bridgeApp) handleClearUnread(w http.ResponseWriter, r *http.Request) {
	if err := a.inbox.ClearAllUnread(); err != nil {
		writeJSON(w, http.StatusInternalServerError, map[string]string{"error": err.Error()})
		return
	}
	writeJSON(w, http.StatusOK, map[string]string{"status": "cleared"})
}

func (a *bridgeApp) handleEvent(rawEvt any) {
	switch evt := rawEvt.(type) {
	case *events.Message:
		a.onMessage(evt)
	case *events.HistorySync:
		a.onHistorySync(evt)
	case *events.Mute:
		if evt.Action != nil {
			muted := evt.Action.GetMuted()
			muteEnd := evt.Action.GetMuteEndTimestamp()
			_ = a.inbox.SetMute(evt.JID.String(), muted, muteEnd)
		}
	case *events.Archive:
		if evt.Action != nil {
			_ = a.inbox.SetArchived(evt.JID.String(), evt.Action.GetArchived())
		}
	case *events.MarkChatAsRead:
		if evt.Action != nil && evt.Action.GetRead() {
			_ = a.inbox.SetUnreadCount(evt.JID.String(), 0)
		}
	case *events.Receipt:
		if evt.Type == types.ReceiptTypeReadSelf {
			_ = a.inbox.SetUnreadCount(evt.Chat.String(), 0)
		}
	}
}

func (a *bridgeApp) onMessage(evt *events.Message) {
	if evt.Info.Chat.Server == types.BroadcastServer || evt.Info.Chat == types.StatusBroadcastJID {
		return
	}
	text := extractMessageText(evt.Message)
	if text == "" {
		return
	}

	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer cancel()

	chatJID := evt.Info.Chat
	isGroup := chatJID.Server == types.GroupServer
	chatName := a.resolveChatName(ctx, chatJID, evt.Info.PushName, isGroup)
	sender := a.resolveSenderName(ctx, evt.Info.Sender, evt.Info.PushName, evt.Info.IsFromMe)

	muted, muteEnd, archived := a.lookupChatSettings(ctx, chatJID)

	_ = a.inbox.RecordIncomingMessage(
		chatJID.String(),
		chatName,
		isGroup,
		muted,
		muteEnd,
		archived,
		evt.Info.ID,
		sender,
		text,
		evt.Info.Timestamp,
		evt.Info.IsFromMe,
		true,
	)
}

func (a *bridgeApp) onHistorySync(evt *events.HistorySync) {
	if evt.Data == nil {
		return
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()

	for _, conv := range evt.Data.GetConversations() {
		rawID := conv.GetID()
		if rawID == "" || strings.HasSuffix(rawID, "@broadcast") || rawID == "status@broadcast" {
			continue
		}
		jid, err := types.ParseJID(rawID)
		if err != nil {
			continue
		}
		isGroup := jid.Server == types.GroupServer
		chatName := strings.TrimSpace(conv.GetName())
		if chatName == "" {
			chatName = a.resolveChatName(ctx, jid, "", isGroup)
		}

		muteEnd := int64(conv.GetMuteEndTime())
		muted := muteEnd != 0 && (muteEnd == -1 || muteEnd > time.Now().UTC().Unix())
		archived := conv.GetArchived()

		if !muted || !archived {
			sMuted, sEnd, sArch := a.lookupChatSettings(ctx, jid)
			if sMuted {
				muted = true
				muteEnd = sEnd
			}
			if sArch {
				archived = true
			}
		}

		unreadCount := conv.GetUnreadCount()
		lastUnix := int64(conv.GetLastMsgTimestamp())
		if lastUnix == 0 {
			lastUnix = int64(conv.GetConversationTimestamp())
		}

		var msgs []MessageDTO
		for _, hm := range conv.GetMessages() {
			wmi := hm.GetMessage()
			if wmi == nil || wmi.GetMessage() == nil {
				continue
			}
			text := extractMessageText(wmi.GetMessage())
			if text == "" {
				continue
			}
			key := wmi.GetKey()
			fromMe := key.GetFromMe()
			sender := wmi.GetPushName()
			if fromMe {
				sender = "Me"
			} else if sender == "" {
				if p := key.GetParticipant(); p != "" {
					sender = p
				} else {
					sender = chatName
				}
			}
			ts := time.Unix(int64(wmi.GetMessageTimestamp()), 0).UTC()
			if int64(wmi.GetMessageTimestamp()) > lastUnix {
				lastUnix = int64(wmi.GetMessageTimestamp())
			}
			msgs = append(msgs, MessageDTO{
				ID:        key.GetID(),
				Sender:    sender,
				Text:      text,
				Timestamp: ts,
				IsFromMe:  fromMe,
			})
		}

		_ = a.inbox.SyncConversation(
			jid.String(),
			chatName,
			isGroup,
			muted,
			muteEnd,
			archived,
			unreadCount,
			lastUnix,
			msgs,
		)
	}
}

func (a *bridgeApp) lookupChatSettings(ctx context.Context, jid types.JID) (bool, int64, bool) {
	settings, err := a.client.Store.ChatSettings.GetChatSettings(ctx, jid)
	if err != nil {
		return false, 0, false
	}
	muted := !settings.MutedUntil.IsZero() && settings.MutedUntil.After(time.Now())
	var muteEnd int64
	if muted {
		muteEnd = settings.MutedUntil.Unix()
	}
	return muted, muteEnd, settings.Archived
}

func (a *bridgeApp) resolveChatName(ctx context.Context, jid types.JID, pushName string, isGroup bool) string {
	if isGroup {
		if info, err := a.client.GetGroupInfo(ctx, jid); err == nil && info.Name != "" {
			return info.Name
		}
	} else {
		lookupJID := jid
		if jid.Server == types.HiddenUserServer {
			if pn, err := a.client.Store.LIDs.GetPNForLID(ctx, jid); err == nil && !pn.IsEmpty() {
				lookupJID = pn
			}
		}
		if contact, err := a.client.Store.Contacts.GetContact(ctx, lookupJID); err == nil && contact.Found {
			if contact.FullName != "" {
				return contact.FullName
			}
			if contact.PushName != "" {
				return contact.PushName
			}
		}
		if pushName != "" {
			return pushName
		}
		if lookupJID.User != "" {
			return lookupJID.User
		}
	}
	return jid.User
}

func (a *bridgeApp) resolveSenderName(ctx context.Context, jid types.JID, pushName string, fromMe bool) string {
	if fromMe {
		return "Me"
	}
	lookupJID := jid
	if jid.Server == types.HiddenUserServer {
		if pn, err := a.client.Store.LIDs.GetPNForLID(ctx, jid); err == nil && !pn.IsEmpty() {
			lookupJID = pn
		}
	}
	if contact, err := a.client.Store.Contacts.GetContact(ctx, lookupJID); err == nil && contact.Found {
		if contact.FullName != "" {
			return contact.FullName
		}
		if contact.PushName != "" {
			return contact.PushName
		}
	}
	if pushName != "" {
		return pushName
	}
	if lookupJID.User != "" {
		return lookupJID.User
	}
	return jid.User
}

func extractMessageText(msg *waE2E.Message) string {
	if msg == nil {
		return ""
	}
	if t := msg.GetConversation(); t != "" {
		return strings.TrimSpace(t)
	}
	if ext := msg.GetExtendedTextMessage(); ext != nil && ext.GetText() != "" {
		return strings.TrimSpace(ext.GetText())
	}
	if img := msg.GetImageMessage(); img != nil && img.GetCaption() != "" {
		return strings.TrimSpace("[image] " + img.GetCaption())
	}
	if vid := msg.GetVideoMessage(); vid != nil && vid.GetCaption() != "" {
		return strings.TrimSpace("[video] " + vid.GetCaption())
	}
	if doc := msg.GetDocumentMessage(); doc != nil {
		if doc.GetCaption() != "" {
			return strings.TrimSpace("[doc] " + doc.GetCaption())
		}
		if doc.GetFileName() != "" {
			return strings.TrimSpace("[doc] " + doc.GetFileName())
		}
	}
	return ""
}

func writeJSON(w http.ResponseWriter, status int, payload any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(payload)
}

func loadEnv() {
	if err := godotenv.Load(); err != nil {
		if home, err := os.UserHomeDir(); err == nil {
			_ = godotenv.Load(filepath.Join(home, ".config", "aokiro-reminder", ".env"))
		}
	}
}

func defaultSessionPath() string {
	home, err := os.UserHomeDir()
	if err != nil {
		return "wa-session.db"
	}
	return filepath.Join(home, ".local", "share", "ghost", "wa-session.db")
}

func envOr(key, fallback string) string {
	if v := strings.TrimSpace(os.Getenv(key)); v != "" {
		return v
	}
	return fallback
}
