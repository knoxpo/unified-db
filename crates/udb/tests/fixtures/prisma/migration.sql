-- What `prisma migrate dev` makes of schema.prisma and domain.prisma (Prisma 6, PostgreSQL),
-- with the two hand edits a Prisma project makes for what its schema cannot say: the
-- sequence a dbgenerated default names, and the generated tsvector column.

-- CreateEnum
CREATE TYPE "Role" AS ENUM ('ADMIN', 'MEMBER');

-- CreateEnum
CREATE TYPE "Status" AS ENUM ('open', 'done');

-- Hand edit: the sequence of posts.number.
CREATE SEQUENCE "post_number_seq";

-- CreateTable
CREATE TABLE "users" (
    "id" UUID NOT NULL,
    "email" VARCHAR(320) NOT NULL,
    "handle" TEXT NOT NULL,
    "role" "Role" NOT NULL DEFAULT 'MEMBER',
    "name" TEXT NOT NULL DEFAULT '',
    "age" SMALLINT,
    "visits" INTEGER NOT NULL DEFAULT 0,
    "points" BIGINT NOT NULL DEFAULT 0,
    "score" REAL NOT NULL DEFAULT 0,
    "ratio" DOUBLE PRECISION NOT NULL DEFAULT 1.5,
    "balance" DECIMAL(12,2) NOT NULL DEFAULT 0,
    "active" BOOLEAN NOT NULL DEFAULT true,
    "avatar" BYTEA,
    "settings" JSONB NOT NULL DEFAULT '{}',
    "tags" TEXT[],
    "seenAt" TIMESTAMPTZ(6) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "bornOn" DATE,
    "wakeAt" TIME(0),
    "localAt" TIMESTAMP(3),
    "created_at" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updated_at" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "manager_id" UUID,

    CONSTRAINT "users_pkey" PRIMARY KEY ("id")
);

-- CreateTable
CREATE TABLE "profiles" (
    "user_id" UUID NOT NULL,
    "bio" TEXT NOT NULL,

    CONSTRAINT "profiles_pkey" PRIMARY KEY ("user_id")
);

-- CreateTable
CREATE TABLE "teams" (
    "org_id" TEXT NOT NULL,
    "id" INTEGER NOT NULL,
    "name" TEXT NOT NULL,

    CONSTRAINT "teams_pkey" PRIMARY KEY ("org_id","id")
);

-- CreateTable
CREATE TABLE "Membership" (
    "org_id" TEXT NOT NULL,
    "team_id" INTEGER NOT NULL,
    "user_id" UUID NOT NULL,

    CONSTRAINT "Membership_pkey" PRIMARY KEY ("org_id","team_id","user_id")
);

-- CreateTable
CREATE TABLE "posts" (
    "id" SERIAL NOT NULL,
    "number" INTEGER NOT NULL DEFAULT nextval('post_number_seq'::regclass),
    "slug" TEXT NOT NULL DEFAULT 'p_'::text || md5((random())::text),
    "author_id" UUID NOT NULL,
    "title" TEXT NOT NULL,
    "body" TEXT NOT NULL,
    "status" "Status" NOT NULL DEFAULT 'open',
    "labels" TEXT[],
    "data" JSONB NOT NULL DEFAULT '{}',
    "published_at" TIMESTAMP(3),
    -- Hand edit: Prisma writes `tsvector DEFAULT …`; the project made it a generated column.
    "search_document" tsvector GENERATED ALWAYS AS (to_tsvector('simple'::regconfig, ((title || ' '::text) || body))) STORED,

    CONSTRAINT "posts_pkey" PRIMARY KEY ("id")
);

-- CreateIndex
CREATE UNIQUE INDEX "users_email_key" ON "users"("email");

-- CreateIndex
CREATE UNIQUE INDEX "users_handle_unique" ON "users"("handle");

-- CreateIndex
CREATE INDEX "users_role_created_at_idx" ON "users"("role", "created_at");

-- CreateIndex
CREATE UNIQUE INDEX "teams_org_id_name_key" ON "teams"("org_id", "name");

-- CreateIndex
CREATE UNIQUE INDEX "posts_one_slug" ON "posts"("author_id", "slug");

-- CreateIndex
CREATE INDEX "posts_labels_idx" ON "posts" USING GIN ("labels");

-- CreateIndex
CREATE INDEX "posts_data_path" ON "posts" USING GIN ("data" jsonb_path_ops);

-- CreateIndex
CREATE INDEX "posts_search" ON "posts" USING GIN ("search_document");

-- CreateIndex
CREATE INDEX "posts_published" ON "posts"("author_id") WHERE (published_at IS NOT NULL);

-- CreateIndex
CREATE INDEX "posts_status_idx" ON "posts" USING HASH ("status");

-- AddForeignKey
ALTER TABLE "users" ADD CONSTRAINT "users_manager_id_fkey" FOREIGN KEY ("manager_id") REFERENCES "users"("id") ON DELETE SET NULL ON UPDATE CASCADE;

-- AddForeignKey
ALTER TABLE "profiles" ADD CONSTRAINT "profiles_user_id_fkey" FOREIGN KEY ("user_id") REFERENCES "users"("id") ON DELETE CASCADE ON UPDATE CASCADE;

-- AddForeignKey
ALTER TABLE "Membership" ADD CONSTRAINT "Membership_org_id_team_id_fkey" FOREIGN KEY ("org_id", "team_id") REFERENCES "teams"("org_id", "id") ON DELETE CASCADE ON UPDATE NO ACTION;

-- AddForeignKey
ALTER TABLE "Membership" ADD CONSTRAINT "Membership_user_id_fkey" FOREIGN KEY ("user_id") REFERENCES "users"("id") ON DELETE RESTRICT ON UPDATE CASCADE;

-- AddForeignKey
ALTER TABLE "posts" ADD CONSTRAINT "posts_author_id_fkey" FOREIGN KEY ("author_id") REFERENCES "users"("id") ON DELETE RESTRICT ON UPDATE CASCADE;
