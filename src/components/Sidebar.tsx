import React from 'react';
import { X, Sparkles } from 'lucide-react';
import type { Card, Chat } from '../api/client';
import { CharacterList } from './CharacterList';
import { ChatList } from './ChatList';
import { UserMenu } from './UserMenu';

export type SidebarProps = {
  cards: Card[];
  cardId: string;
  setCardId: (id: string) => void;
  search: string;
  setSearch: (v: string) => void;
  mobile: boolean;
  setMobile: (m: boolean) => void;
  busy: boolean;
  newChat: () => void;
  setCreateDialog: React.Dispatch<React.SetStateAction<boolean>>;
  fileInput: React.RefObject<HTMLInputElement>;
  importCard: (files?: FileList | File[] | null) => Promise<void>;
  deleteCard: (item: Card) => Promise<void>;
  chats: Chat[];
  chatId: string;
  selectChat: (id: string) => void;
  deleteChat: (id: string) => void;
  renameChat: (id: string, title: string) => void;
  exportChat: (id: string, title: string) => void;
  importChat: (file?: File | null) => Promise<void>;
  openSettings: () => void;
};

export function Sidebar({
  cards,
  cardId,
  setCardId,
  search,
  setSearch,
  mobile,
  setMobile,
  busy,
  newChat,
  setCreateDialog,
  fileInput,
  importCard,
  deleteCard,
  chats,
  chatId,
  selectChat,
  deleteChat,
  renameChat,
  exportChat,
  importChat,
  openSettings,
}: SidebarProps) {
  return (
    <aside className={`left-sidebar ${mobile ? 'mobile-open' : ''}`}>
      <div className="brand">
        <div className="brand-mark"><Sparkles size={18} /></div>
        <div>
          <strong>酌</strong><span>ZHUO</span>
        </div>
        <button className="mobile-close" onClick={() => setMobile(false)}><X /></button>
      </div>
      <CharacterList
        cards={cards}
        cardId={cardId}
        setCardId={setCardId}
        search={search}
        setSearch={setSearch}
        busy={busy}
        setCreateDialog={setCreateDialog}
        fileInput={fileInput}
        importCard={importCard}
        deleteCard={deleteCard}
      />
      <ChatList
        chats={chats}
        chatId={chatId}
        selectChat={selectChat}
        busy={busy}
        cardId={cardId}
        newChat={newChat}
        deleteChat={deleteChat}
        renameChat={renameChat}
        exportChat={exportChat}
        importChat={importChat}
      />
      <UserMenu openSettings={openSettings} />
    </aside>
  );
}
